use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use std::{io::Write, net::TcpListener, net::TcpStream};

const ISOLATED_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
#[path = "support/github_selected_source.rs"]
mod github_selected_source;
#[path = "support/source_diagnostics.rs"]
mod source_diagnostics;
#[path = "support/source_switch.rs"]
mod source_switch;
#[path = "support/system_source.rs"]
mod system_source;
const FIXTURE_SERVER_TIMEOUT: Duration = Duration::from_secs(10);

fn osdk() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_osdk"))
}

fn platform_key() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-arm64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-arm64"
    }
}

#[test]
fn github_action_metadata_is_valid_and_uses_a_pinned_cache_action() {
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let raw = std::fs::read_to_string(repository.join("action.yml")).unwrap();
    let metadata: serde_yaml::Value = serde_yaml::from_str(&raw).unwrap();
    assert_eq!(metadata["runs"]["using"].as_str(), Some("composite"));
    assert_eq!(
        metadata["inputs"]["frozen"]["default"].as_str(),
        Some("true")
    );
    assert_eq!(
        metadata["inputs"]["allow-deps-tool-install"]["default"].as_str(),
        Some("false")
    );

    let steps = metadata["runs"]["steps"].as_sequence().unwrap();
    let cache_step = steps
        .iter()
        .find(|step| step["uses"].as_str().is_some())
        .expect("composite action must contain a cache step");
    let cache = cache_step["uses"].as_str().unwrap();
    assert_eq!(
        cache,
        "actions/cache@0057852bfaa89a56745cba8c7296529d2fc39830"
    );
    let cache_key = cache_step["with"]["key"].as_str().unwrap();
    assert!(cache_key.contains("runner.os"));
    assert!(cache_key.contains("runner.arch"));
    assert!(cache_key.contains("outputs.version"));
    for lock in ["**/osdk.lock", "**/Cargo.lock", "**/pnpm-lock.yaml"] {
        assert!(cache_key.contains(lock), "cache key does not cover {lock}");
    }
    let cache_paths = cache_step["with"]["path"].as_str().unwrap();
    assert!(cache_paths.contains("/osdk/data"));
    assert!(cache_paths.contains("/osdk/cache"));
}

#[cfg(not(windows))]
#[test]
fn github_action_unix_helpers_complete_the_ci_contract() {
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let status = Command::new("bash")
        .arg(repository.join("scripts/test-github-action.sh"))
        .current_dir(&repository)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(windows)]
#[test]
fn github_action_windows_helpers_complete_the_ci_contract() {
    // The Windows GNU suite runs under Wine on Linux. It validates the Windows
    // Rust paths, but a Windows child process cannot launch the Linux host's
    // `pwsh`; the native Windows CI job runs this PowerShell contract instead.
    if std::env::var_os("WINEPREFIX").is_some() {
        return;
    }
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let status = Command::new("pwsh")
        .args(["-NoProfile", "-File"])
        .arg(repository.join("scripts/test-github-action.ps1"))
        .current_dir(&repository)
        .status()
        .unwrap();
    assert!(status.success());
}

fn run_isolated(root: &Path, args: &[&str]) -> Output {
    run_isolated_in(root, root, args)
}

fn run_isolated_in(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    run_isolated_in_with_env(root, cwd, args, &[])
}

#[cfg(feature = "scripts")]
fn run_freshness_fixture(root: &Path, args: &[&str]) -> String {
    let output = run_isolated_in_with_env(root, root, args, &[("OSDK_LANG", "en")]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    format!("{stdout}\n{stderr}")
}

#[cfg(feature = "scripts")]
#[test]
fn hash_task_recreates_a_deleted_output() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("input.txt"), "fixture\n").unwrap();
    std::fs::create_dir(root.join("dist")).unwrap();
    std::fs::write(
        root.join("osdk.toml"),
        r#"
[tasks.build]
lua = """
assert(osdk.fs.write('dist/result.txt', assert(osdk.fs.read('input.txt'))))
print('TASK_EXECUTED')
"""
sources = ["input.txt"]
outputs = ["dist/result.txt"]
freshness = "hash"
"#,
    )
    .unwrap();

    let run = |args: &[&str]| run_freshness_fixture(root, args);
    run(&["--yes", "trust", "./osdk.toml"]);
    let result = root.join("dist/result.txt");
    assert!(run(&["run", "build"]).contains("TASK_EXECUTED"));
    assert_eq!(std::fs::read(&result).unwrap(), b"fixture\n");
    let unchanged = run(&["run", "build"]);
    assert!(unchanged.contains("up to date, skipped"), "{unchanged}");
    assert!(!unchanged.contains("TASK_EXECUTED"), "{unchanged}");

    std::fs::remove_file(&result).unwrap();
    let preview = run(&["run", "build", "--dry-run"]);
    assert!(preview.contains("outputs missing"), "{preview}");
    assert!(!result.exists(), "dry-run must not recreate the output");
    let rebuilt = run(&["run", "build"]);
    assert!(rebuilt.contains("TASK_EXECUTED"), "{rebuilt}");
    assert_eq!(std::fs::read(&result).unwrap(), b"fixture\n");
}

#[cfg(feature = "scripts")]
#[test]
fn hash_task_recreates_an_output_when_only_excluded_files_remain() {
    assert_hash_task_excludes_temporary_output("dist/./libs/*.so", "!dist/libs/*.tmp.so");
    #[cfg(unix)]
    assert_hash_task_excludes_temporary_output("dist/./libs/*.so", r"!dist/\./libs/*.tmp.so");
}

#[cfg(all(windows, feature = "scripts"))]
#[test]
fn hash_task_recreates_an_output_with_a_windows_dot_segment_in_the_exclusion() {
    assert_hash_task_excludes_temporary_output(r"dist\libs\*.so", r"!dist\.\libs\*.tmp.so");
}

#[cfg(feature = "scripts")]
fn assert_hash_task_excludes_temporary_output(include: &str, exclusion: &str) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("input.txt"), "fixture\n").unwrap();
    std::fs::write(
        root.join("osdk.toml"),
        format!(
            r#"
[tasks.build]
lua = """
assert(osdk.fs.write('dist/libs/libdemo.so', assert(osdk.fs.read('input.txt'))))
assert(osdk.fs.write('dist/libs/libdemo.tmp.so', 'temporary'))
print('TASK_EXECUTED')
"""
sources = ['input.txt']
outputs = ['{include}', '{exclusion}']
freshness = 'hash'
"#,
        ),
    )
    .unwrap();

    let run = |args: &[&str]| run_freshness_fixture(root, args);
    run(&["--yes", "trust", "./osdk.toml"]);
    let result = root.join("dist/libs/libdemo.so");
    assert!(run(&["run", "build"]).contains("TASK_EXECUTED"));
    let preview = run(&["run", "build", "--dry-run"]);
    assert!(
        preview.contains("up to date, would be skipped"),
        "{include}, {exclusion}: {preview}"
    );
    let unchanged = run(&["run", "build"]);
    assert!(unchanged.contains("up to date, skipped"), "{unchanged}");
    assert!(!unchanged.contains("TASK_EXECUTED"), "{unchanged}");

    std::fs::remove_file(&result).unwrap();
    assert!(root.join("dist/libs/libdemo.tmp.so").is_file());
    let preview = run(&["run", "build", "--dry-run"]);
    assert!(
        preview.contains("outputs missing"),
        "{exclusion}: {preview}"
    );
    assert!(!result.exists(), "dry-run must not recreate the output");
    let rebuilt = run(&["run", "build"]);
    assert!(rebuilt.contains("TASK_EXECUTED"), "{rebuilt}");
    assert_eq!(std::fs::read(&result).unwrap(), b"fixture\n");
}

#[cfg(feature = "scripts")]
#[test]
fn hash_task_rebuilds_when_a_source_with_literal_brackets_changes() {
    let pattern = "src/**/[[]slug[]].tsx";
    assert_hash_task_glob_freshness("src/pages/[slug].tsx", pattern, true);
    assert_hash_task_glob_freshness("src/pages/s.tsx", pattern, false);
    assert_hash_task_glob_freshness("[slug].tsx", "./[[]slug[]].tsx", true);
}

#[cfg(feature = "scripts")]
#[test]
fn hash_task_source_globs_use_backslashes_as_windows_separators() {
    let windows = cfg!(windows);
    assert_hash_task_glob_freshness("src/main.rs", r"src\*.rs", windows);
    assert_hash_task_glob_freshness("src/a.rs", r"src\[ab].rs", windows);
    assert_hash_task_glob_freshness("src/pages/]index.tsx", r"src\pages\]index.tsx", windows);
}

#[cfg(feature = "scripts")]
#[test]
fn hash_task_source_globs_use_backslashes_as_unix_escapes() {
    let unix = cfg!(unix);
    for (source, pattern) in [
        ("src[ab].rs", r"src\[ab].rs"),
        ("src/pages/[slug].tsx", r"src/**/\[slug\].tsx"),
        ("[slug].tsx", r"\[slug\].tsx"),
        ("[slug].tsx", r"./\[slug\].tsx"),
        ("page.[slug].tsx", r"page\.\[slug\].tsx"),
        ("page-[slug].tsx", r"page-\[slug\]\.tsx"),
    ] {
        assert_hash_task_glob_freshness(source, pattern, unix);
    }
    if unix {
        // Windows does not allow a literal `*` in a filename.
        assert_hash_task_glob_freshness("src*.rs", r"src\*.rs", true);
    }
}

#[cfg(feature = "scripts")]
fn assert_hash_task_glob_freshness(source_path: &str, pattern: &str, tracked: bool) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source = root.join(source_path);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "original").unwrap();
    // Keep one input matched even when the glob intentionally misses the source.
    std::fs::write(root.join("manifest.json"), "{}").unwrap();
    std::fs::write(
        root.join("osdk.toml"),
        format!(
            r#"
[tasks.build]
lua = """
assert(osdk.fs.write('dist/result.txt', assert(osdk.fs.read('{source_path}'))))
print('TASK_EXECUTED')
"""
sources = ['manifest.json', '{pattern}']
outputs = ["dist/result.txt"]
freshness = "hash"
"#
        ),
    )
    .unwrap();

    let run = |args: &[&str]| run_freshness_fixture(root, args);
    run(&["--yes", "trust", "./osdk.toml"]);
    let result = root.join("dist/result.txt");
    assert!(run(&["run", "build"]).contains("TASK_EXECUTED"));
    assert_eq!(std::fs::read(&result).unwrap(), b"original");
    let unchanged = run(&["run", "build"]);
    assert!(unchanged.contains("up to date, skipped"), "{unchanged}");
    assert!(!unchanged.contains("TASK_EXECUTED"), "{unchanged}");

    std::fs::write(&source, "updated").unwrap();
    let changed = run(&["run", "build"]);
    assert_eq!(
        changed.contains("TASK_EXECUTED"),
        tracked,
        "{pattern} tracking {source_path}: {changed}"
    );
    assert_eq!(
        changed.contains("up to date, skipped"),
        !tracked,
        "{pattern} tracking {source_path}: {changed}"
    );
    let expected = if tracked { "updated" } else { "original" };
    assert_eq!(std::fs::read(&result).unwrap(), expected.as_bytes());
}

#[cfg(feature = "scripts")]
#[test]
fn task_arguments_drive_hash_freshness_in_run_and_preview() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("input.txt"), "fixture\n").unwrap();
    std::fs::write(
        root.join("osdk.toml"),
        r#"
[tasks.prepare]
lua = "osdk.fs.write('dist/prepared.txt', osdk.env('osdk_arg_variant') or 'none')"
sources = ["input.txt"]
outputs = ["dist/prepared.txt"]
freshness = "hash"

[tasks.member]
lua = "osdk.fs.write('dist/member.txt', osdk.args.variant or 'none')"
sources = ["input.txt"]
outputs = ["dist/member.txt"]
freshness = "hash"

[tasks.build]
lua = """
assert(osdk.args.variant == osdk.env('osdk_arg_variant'))
osdk.fs.write('dist/result.txt', osdk.args.variant)
print('TASK_EXECUTED')
"""
depends = ["prepare"]
run_post = [{ tasks = ["member"] }]
sources = ["input.txt"]
outputs = ["dist/result.txt"]
freshness = "hash"

[tasks.build.options.variant]
default = "debug"
choices = ["debug", "release"]
"#,
    )
    .unwrap();

    let run = |args: &[&str]| run_freshness_fixture(root, args);
    run(&["--yes", "trust", "./osdk.toml"]);
    let result = root.join("dist/result.txt");
    assert!(run(&["run", "build"]).contains("TASK_EXECUTED"));
    assert_eq!(std::fs::read(&result).unwrap(), b"debug");

    let same = run(&["run", "build", "--", "--variant=debug"]);
    assert!(same.contains("build: up to date, skipped"), "{same}");
    assert!(!same.contains("TASK_EXECUTED"), "{same}");
    let preview = run(&["run", "build", "--dry-run", "--", "--variant=release"]);
    assert!(
        preview.contains("build:  (task arguments changed)"),
        "{preview}"
    );
    assert!(
        preview.contains("prepare:  (up to date, would be skipped)"),
        "{preview}"
    );
    assert_eq!(std::fs::read(&result).unwrap(), b"debug");

    let changed = run(&["run", "build", "--", "--variant=release"]);
    assert!(changed.contains("TASK_EXECUTED"), "{changed}");
    assert!(
        changed.contains("prepare: up to date, skipped"),
        "{changed}"
    );
    assert_eq!(std::fs::read(&result).unwrap(), b"release");
    assert_eq!(
        std::fs::read(root.join("dist/prepared.txt")).unwrap(),
        b"none"
    );
    assert_eq!(
        std::fs::read(root.join("dist/member.txt")).unwrap(),
        b"none"
    );
    let same = run(&["run", "build", "--", "--variant", "release"]);
    assert!(same.contains("build: up to date, skipped"), "{same}");
    assert!(!same.contains("TASK_EXECUTED"), "{same}");
}

fn run_isolated_in_with_env(
    root: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    let mut command = isolated_command(root, cwd, &osdk());
    command.args(args).envs(env.iter().copied());
    run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT)
}

fn isolated_command(root: &Path, cwd: &Path, program: &Path) -> Command {
    let home = root.join("home");
    let data = root.join("data");
    let cache = root.join("cache");
    let config = root.join("config");
    let store = root.join("store");
    let installs = root.join("installs");
    std::fs::create_dir_all(&home).unwrap();

    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .env_clear()
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("PATH", "")
        .env("LANG", "C")
        .env("OSDK_DATA_DIR", &data)
        .env("OSDK_CACHE_DIR", &cache)
        .env("OSDK_CONFIG_DIR", &config)
        .env("OSDK_STORE_DIR", &store)
        .env("OSDK_INSTALL_DIR", &installs);
    command
}

fn run_with_timeout(mut command: Command, timeout: Duration) -> Output {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let deadline = Instant::now() + timeout;
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break (status, false);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break (child.wait().unwrap(), true);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = Output {
        status,
        stdout: stdout_reader.join().unwrap(),
        stderr: stderr_reader.join().unwrap(),
    };
    if timed_out {
        panic!(
            "isolated command timed out after {timeout:?}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    output
}

#[cfg(unix)]
fn write_executable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn directory_overrides_reject_files_before_creating_any_roots() {
    let file = "settings file.toml";
    for (key, path) in [
        ("OSDK_DATA_DIR", file),
        ("OSDK_CACHE_DIR", file),
        ("OSDK_CONFIG_DIR", file),
        ("OSDK_STORE_DIR", file),
        ("OSDK_INSTALL_DIR", file),
        ("OSDK_CONFIG_DIR", "settings file.toml/"),
        ("OSDK_CONFIG_DIR", "settings file.toml/sub/dir"),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::write(root.join(file), b"untouched").unwrap();
        let output = run_isolated_in_with_env(root, root, &["config", "path"], &[(key, path)]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{key}: {stderr}");
        assert!(
            stderr.contains(key) && stderr.contains(path) && stderr.contains("not a directory"),
            "{key}: {stderr}"
        );
        assert_eq!(std::fs::read(root.join(file)).unwrap(), b"untouched");
        for name in ["data", "cache", "config", "store", "installs"] {
            assert!(!root.join(name).exists(), "{key}: created {name}");
        }
    }
}

#[cfg(windows)]
#[test]
fn directory_overrides_respect_windows_parent_navigation() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("file"), b"keep").unwrap();
    let output = run_isolated_in_with_env(
        root,
        root,
        &["config", "path"],
        &[("OSDK_CONFIG_DIR", r"file\..\new\config")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("new/config").is_dir());
}

#[cfg(unix)]
#[test]
fn directory_overrides_follow_symlinks_and_preserve_lookup_errors() {
    use std::os::unix::fs::symlink;

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    symlink("target", root.join("alias")).unwrap();
    let target = root.join("target");
    let run = |path: &str| {
        run_isolated_in_with_env(root, root, &["cache", "dir"], &[("OSDK_CACHE_DIR", path)])
    };

    symlink("alias", &target).unwrap();
    let output = run("alias");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("io error at alias"), "{stderr}");
    assert!(!stderr.contains("not a directory"), "{stderr}");

    std::fs::remove_file(&target).unwrap();
    std::fs::write(&target, b"keep").unwrap();
    for path in ["alias", "alias/"] {
        let output = run(path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(
            stderr.contains("OSDK_CACHE_DIR") && stderr.contains(path),
            "{stderr}"
        );
    }

    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir(&target).unwrap();
    assert!(run("alias").status.success());
    assert!(target.join("downloads").is_dir());
}

#[test]
fn pkg_reports_invalid_keys_in_text_and_json() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(
        root.join("osdk.toml"),
        "[sys.pkg]\n\"atp:\" = \"latest\"\n\"atp:libssl-dev\" = \"latest\"\n",
    )
    .unwrap();
    let diagnoses = [
        "`atp:` has a manager prefix but no package id; known managers: \
         winget, brew, apt, apk, pacman, dnf; did you mean `apt:`?",
        "`atp:libssl-dev` names an unknown manager `atp`; use one of \
         winget, brew, apt, apk, pacman, dnf; did you mean `apt:`?",
    ];
    for command in [
        &["status"][..],
        &["status", "--missing"],
        &["plan"],
        &["plan", "--detailed-exitcode"],
        &["apply", "--dry-run"],
        &["apply", "--yes"],
    ] {
        for json in [false, true] {
            let mut args = vec!["pkg"];
            args.extend_from_slice(command);
            if json {
                args.push("--json");
            }
            let output = run_isolated(root, &args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(stderr.contains("[sys.pkg]"), "{args:?}: {stderr}");
            if command[0] == "status" {
                if json {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
                        serde_json::json!({
                            "schema_version": 1,
                            "packages": [],
                            "invalid_keys": diagnoses,
                        })
                    );
                } else {
                    for diagnosis in diagnoses {
                        assert!(stdout.contains(&format!("invalid entry: {diagnosis}")));
                    }
                }
                continue;
            }
            for diagnosis in diagnoses {
                assert!(stderr.contains(diagnosis), "{args:?}: {stderr}");
            }
            if json {
                let mut expected = serde_json::json!({
                    "refused": {
                        "reason": "invalid-package-keys",
                        "detail": { "invalid_keys": diagnoses },
                    },
                });
                if command[0] == "apply" {
                    expected["applied"] = false.into();
                }
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
                    expected,
                    "{args:?}"
                );
            } else {
                assert!(stdout.is_empty(), "{args:?}: {stdout}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn pkg_plan_distinguishes_bad_keys_missing_packages_and_installed_packages() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let query = root.join("query.log");
    let env = [
        ("PATH", bin.to_str().unwrap()),
        ("QUERY_LOG", query.to_str().unwrap()),
    ];
    let header = "[sys.pkg]\n\"apt:libssl-dev\" = \"latest\"\n";
    for (extra_key, query_result, expected_exit) in [
        ("\"atp:libssl-dev\" = \"latest\"\n", "exit 1", 1),
        ("", "exit 1", 2),
        ("", "printf '3.0.0\\n'", 0),
    ] {
        std::fs::write(root.join("osdk.toml"), format!("{header}{extra_key}")).unwrap();
        write_executable(
            &bin.join("dpkg-query"),
            &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$QUERY_LOG\"\n{query_result}\n"),
        );
        for json in [false, true] {
            std::fs::write(&query, "").unwrap();
            let mut args = vec!["pkg", "plan", "--detailed-exitcode"];
            if json {
                args.push("--json");
            }
            let output = run_isolated_in_with_env(root, root, &args, &env);
            assert_eq!(output.status.code(), Some(expected_exit), "{output:?}");
            let queries = std::fs::read_to_string(&query).unwrap();
            if expected_exit == 1 {
                assert!(queries.is_empty(), "{queries}");
                continue;
            }
            assert_eq!(queries, "-W -f=${Version} libssl-dev\n");
            assert!(output.stderr.is_empty(), "{output:?}");
            if json {
                let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                if expected_exit == 2 {
                    let installs = plan["installs"].as_array().unwrap();
                    assert_eq!(installs.len(), 1);
                    assert_eq!(installs[0]["id"], "libssl-dev");
                    assert_eq!(installs[0]["version"], "latest");
                    assert_eq!(plan["skipped"], serde_json::json!([]));
                } else {
                    assert_eq!(
                        plan,
                        serde_json::json!({
                            "installs": [],
                            "skipped": [{"id": "libssl-dev", "reason": "already-satisfied"}],
                        })
                    );
                }
            } else {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let expected = if expected_exit == 2 {
                    "apt-get install -y libssl-dev"
                } else {
                    "already installed"
                };
                assert!(stdout.contains(expected), "{stdout}");
            }
        }
    }
}

#[cfg(not(windows))]
fn accept_fixture_connection(listener: &TcpListener, context: &str) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + FIXTURE_SERVER_TIMEOUT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                // Accepted sockets may inherit the listener's nonblocking mode
                // on macOS and Windows. Switch back to blocking I/O before the
                // fixture reads a complete HTTP request.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
                    .unwrap();
                stream
                    .set_write_timeout(Some(FIXTURE_SERVER_TIMEOUT))
                    .unwrap();
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    panic!(
                        "{context}: no loopback request arrived within {:?}",
                        FIXTURE_SERVER_TIMEOUT
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("{context}: accepting loopback request failed: {error}"),
        }
    }
}

#[cfg(not(windows))]
fn conda_source_fixture(native: bool, merged_field: Option<&str>) {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::fs::create_dir(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        format!(
            r#"
[sources."conda:fixture-tool"]
disable = ["anaconda", "tuna", "bfsu", "nju"]
[[sources."conda:fixture-tool".custom]]
id = "fallback"
kind = "custom"
download_url = "{endpoint}/fallback"
"#
        ),
    )
    .unwrap();
    let condarc = root.join("explicit-condarc");
    let prefix = root.join("environment");
    if let Some(field) = merged_field {
        std::fs::create_dir(root.join("home")).unwrap();
        std::fs::create_dir(&prefix).unwrap();
        std::fs::write(
            root.join("home/.condarc"),
            format!("{field}: [{endpoint}/private/tools, {endpoint}/private/tools]\n"),
        )
        .unwrap();
        std::fs::write(
            prefix.join(".condarc"),
            format!("{field}: [{endpoint}/private/deps, {endpoint}/private/deps]\n"),
        )
        .unwrap();
    }
    let selected = if native {
        if merged_field.is_none() {
            std::fs::write(&condarc, format!("channel_alias: {endpoint}/private\n")).unwrap();
        }
        "private"
    } else {
        "fallback"
    };
    let archive = include_bytes!("fixtures/conda-local-source.tar.bz2");
    let checksum =
        osdk_core::pipeline::verify::hash_bytes(archive, osdk_core::pipeline::HashAlgo::Sha256);
    let package = "fixture-tool-1.2.3-0.tar.bz2";
    let repodata = serde_json::json!({
        "info": { "subdir": "noarch" },
        "packages": { (package): {
            "name": "fixture-tool", "version": "1.2.3", "build": "0", "build_number": 0,
            "subdir": "noarch", "depends": [], "sha256": checksum, "size": archive.len(),
        } },
    })
    .to_string();
    let dependency_archive = {
        let encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, content) in [
            ("info/index.json", br#"{"name":"fixture-dep","version":"1.0.0","build":"0","build_number":0,"subdir":"noarch","depends":[]}"#.as_slice()),
            ("info/files", b"lib/fixture-dep.txt\n".as_slice()),
            ("lib/fixture-dep.txt", b"dependency from the higher-priority channel\n".as_slice()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, content).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    };
    let dependency_package = "fixture-dep-1.0.0-0.tar.bz2";
    let dependency_repodata = serde_json::json!({"packages": {(dependency_package): {
        "name": "fixture-dep", "version": "1.0.0", "build": "0", "build_number": 0,
        "subdir": "noarch", "depends": [], "size": dependency_archive.len(),
        "sha256": osdk_core::pipeline::verify::hash_bytes(&dependency_archive, osdk_core::pipeline::HashAlgo::Sha256),
    }}}).to_string();
    let mut repodata: serde_json::Value = serde_json::from_str(&repodata).unwrap();
    if merged_field.is_some() {
        repodata["packages"][package]["depends"] = serde_json::json!(["fixture-dep >=1"]);
    }
    if merged_field == Some("default_channels") {
        // Strict priority must pick deps/1.0.0, not the newer tools/2.0.0.
        let mut shadow: serde_json::Value = serde_json::from_str(&dependency_repodata).unwrap();
        let mut shadow = shadow["packages"][dependency_package].take();
        shadow["version"] = serde_json::json!("2.0.0");
        repodata["packages"]["fixture-dep-2.0.0-0.tar.bz2"] = shadow;
    }
    let repodata = repodata.to_string();
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        while !server_stop.load(Ordering::Relaxed) {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(!request.to_ascii_lowercase().contains("\r\nauthorization:"));
            let mut line = request.split_whitespace();
            let method = line.next().unwrap();
            let path = line.next().unwrap();
            requests.push(path.to_string());
            let (status, body): (&str, &[u8]) = if path == "/private/deps/noarch/repodata.json" {
                ("200 OK", dependency_repodata.as_bytes())
            } else if path.ends_with("/noarch/repodata.json") {
                ("200 OK", repodata.as_bytes())
            } else if path.ends_with("/repodata.json") {
                ("200 OK", br#"{"packages":{}}"#)
            } else if path.ends_with(dependency_package) {
                ("200 OK", &dependency_archive)
            } else if path.ends_with(package) {
                ("200 OK", archive)
            } else {
                ("404 Not Found", b"")
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            if method != "HEAD" {
                stream.write_all(body).unwrap();
            }
        }
        requests
    });

    let mut env = vec![("CONDARC", condarc.to_str().unwrap())];
    if let Some(field) = merged_field {
        std::fs::write(&condarc, format!("channel_alias: {endpoint}/private\n")).unwrap();
        if field == "channels" {
            env.push(("CONDA_CHANNELS", "tools,deps"));
        }
        env.push(("CONDA_PREFIX", prefix.to_str().unwrap()));
    }
    let listed = run_isolated_in_with_env(root, root, &["list-remote", "conda:fixture-tool"], &env);
    let installed =
        run_isolated_in_with_env(root, root, &["install", "conda:fixture-tool@1.2.3"], &env);
    stop.store(true, Ordering::Relaxed);
    let requests = server.join().unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert!(String::from_utf8_lossy(&listed.stdout).contains("1.2.3"));
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let channel = if merged_field.is_some() {
        "/private/tools/".to_string()
    } else {
        format!("/{selected}/conda-forge/")
    };
    if merged_field.is_some() {
        assert!(
            requests
                .iter()
                .all(|path| path.starts_with("/private/tools/")
                    || path.starts_with("/private/deps/")),
            "{requests:?}"
        );
        let metadata = requests
            .iter()
            .filter(|path| path.ends_with("/noarch/repodata.json"))
            .collect::<Vec<_>>();
        assert_eq!(
            metadata.len(),
            4,
            "each of the lookup and install processes must query both channels once: {requests:?}"
        );
        assert!(
            metadata
                .iter()
                .any(|path| path.as_str() == "/private/deps/noarch/repodata.json"),
            "{requests:?}"
        );
        assert!(
            metadata
                .iter()
                .any(|path| path.as_str() == "/private/tools/noarch/repodata.json"),
            "{requests:?}"
        );
        // Query downloads are concurrent; selected package origin proves priority.
        assert!(
            !requests
                .iter()
                .any(|path| path.contains("fixture-dep-2.0.0")),
            "{requests:?}"
        );
        assert!(
            requests.contains(&"/private/deps/noarch/fixture-dep-1.0.0-0.tar.bz2".to_string()),
            "{requests:?}"
        );
        assert!(walkdir::WalkDir::new(root.join("installs"))
            .into_iter()
            .filter_map(Result::ok)
            .any(|entry| entry.file_type().is_file()
                && entry.path().ends_with("lib/fixture-dep.txt")));
    } else {
        assert!(
            requests.iter().all(|path| path.starts_with(&channel)),
            "{requests:?}"
        );
    }
    assert!(
        requests.contains(&format!("{channel}noarch/repodata.json")),
        "{requests:?}"
    );
    assert!(
        requests.contains(&format!("{channel}noarch/{package}")),
        "{requests:?}"
    );
    assert!(walkdir::WalkDir::new(root.join("installs"))
        .into_iter()
        .filter_map(Result::ok)
        .any(|entry| entry.file_type().is_file() && entry.path().ends_with("bin/fixture-tool")));
}

#[test]
fn native_source_configuration_does_not_hide_pin_candidates() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".cargo")).unwrap();
    std::fs::write(
        home.join(".cargo/config.toml"),
        "[source.crates-io]\nreplace-with='corp'\n[source.corp]\ndirectory='/unsupported'\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".condarc"),
        "channel_alias: https://user:secret@example.test\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".npmrc"),
        "registry=https://user:secret@example.test\n",
    )
    .unwrap();
    let mut errors = Vec::new();
    for (tool, builtin) in [
        ("cargo:ripgrep", "crates-io"),
        ("conda:ripgrep", "anaconda"),
        ("npm:prettier", "npm"),
    ] {
        for args in [
            vec!["source", "list", tool],
            vec!["source", "pin", tool, builtin],
        ] {
            let output = run_isolated(root, &args);
            if !output.status.success() {
                errors.push(format!(
                    "{args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[cfg(not(windows))]
#[test]
fn native_condarc_routes_version_queries_and_verified_install() {
    conda_source_fixture(true, None);
}

#[cfg(not(windows))]
#[test]
fn absent_condarc_preserves_osdk_conda_sources() {
    conda_source_fixture(false, None);
}

#[cfg(not(windows))]
#[test]
fn native_condarc_merges_home_and_environment_channels_for_the_full_closure() {
    conda_source_fixture(true, Some("channels"));
}

#[cfg(not(windows))]
#[test]
fn native_condarc_merges_default_channels_and_removes_duplicates() {
    conda_source_fixture(true, Some("default_channels"));
}

#[cfg(not(windows))]
fn github_release_transport_fixture(token: Option<&str>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::fs::create_dir(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        format!(
            r#"
[sources."github:private-owner/private-repo"]
disable = ["github", "ghproxy"]
[[sources."github:private-owner/private-repo".custom]]
id = "third-party"
kind = "custom"
index_url = "{endpoint}/relay/"
download_url = "{endpoint}/relay/"
"#
        ),
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        let mut stream = accept_fixture_connection(&listener, "GitHub transport fixture");
        let mut request = Vec::new();
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let request = String::from_utf8(request).unwrap();
        if request.starts_with("CONNECT ") {
            // Do not tunnel traffic outside the fixture. A failed direct
            // connection must end the request, including its mirror fallback.
            stream
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        } else {
            let body = r#"[{"tag_name":"v1.2.3"}]"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        (listener, request)
    });
    let mut env = vec![("HTTPS_PROXY", endpoint.as_str())];
    if let Some(token) = token {
        env.push(("OSDK_GITHUB_TOKEN", token));
    }
    let output = run_isolated_in_with_env(
        root,
        root,
        &["list-remote", "github:private-owner/private-repo"],
        &env,
    );
    let (listener, request) = server.join().unwrap();
    assert!(!request.to_ascii_lowercase().contains("\r\nauthorization:"));
    let _ = listener;
    assert!(
        request.starts_with("GET /relay/repos/private-owner/private-repo/releases?"),
        "{request}"
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1.2.3"));
}

#[cfg(not(windows))]
#[test]
fn github_token_custom_catalog_and_artifact_are_requested_without_authorization() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let artifact = b"#!/bin/sh\nexit 0\n";
    let checksum =
        osdk_core::pipeline::verify::hash_bytes(artifact, osdk_core::pipeline::HashAlgo::Sha256);
    let catalog = serde_json::json!({"schema":1,"releases":[{"tag":"v1.2.3","prerelease":false,"assets":[{"name":"fixture-tool","url":format!("{endpoint}/artifact"),"checksum":format!("sha256:{checksum}"),"os":"linux","arch":"x64","libc":"gnu"}]}]}).to_string();
    let digest = osdk_core::pipeline::verify::hash_bytes(
        catalog.as_bytes(),
        osdk_core::pipeline::HashAlgo::Sha256,
    );
    let server = std::thread::spawn(move || {
        for expected in ["/catalog", "/artifact"] {
            let mut stream = accept_fixture_connection(&listener, "token catalog");
            let mut bytes = Vec::new();
            let mut byte = [0];
            while !bytes.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                bytes.push(byte[0]);
            }
            let request = String::from_utf8(bytes).unwrap();
            assert!(
                request.starts_with(&format!("GET {expected} ")),
                "{request}"
            );
            assert!(!request.to_ascii_lowercase().contains("\r\nauthorization:"));
            let body = if expected == "/catalog" {
                catalog.as_bytes()
            } else {
                artifact.as_slice()
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        }
    });
    let location = format!("catalog-url={endpoint}/catalog");
    let digest = format!("catalog-sha256={digest}");
    let output = run_isolated_in_with_env(
        root,
        root,
        &[
            "install",
            "github:fixture/tool@latest",
            "-o",
            &location,
            "-o",
            &digest,
            "-o",
            "os=linux",
            "-o",
            "arch=x64",
            "-o",
            "libc=gnu",
        ],
        &[("GITHUB_TOKEN", "fixture-token")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    assert!(walkdir::WalkDir::new(root.join("installs"))
        .into_iter()
        .filter_map(Result::ok)
        .any(|entry| entry.file_type().is_file()
            && std::fs::read(entry.path()).is_ok_and(|bytes| bytes == artifact)));
}

#[cfg(not(windows))]
#[test]
fn github_release_transport_with_token_keeps_explicit_relay_without_credentials() {
    github_release_transport_fixture(Some("fixture-github-token"));
}

#[cfg(not(windows))]
#[test]
fn github_release_transport_without_token_keeps_the_configured_mirror() {
    github_release_transport_fixture(None);
}

#[test]
fn android_license_export_merges_records() {
    const LICENSE: &str = "android-sdk-license";
    const PREVIEW: &str = "android-sdk-preview-license";
    const PREVIOUS: &str = "1111111111111111111111111111111111111111";
    const SHARED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NEW: &str = "2222222222222222222222222222222222222222";

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let managed = root.join("installs/android-sdk/licenses");
    let external = root.join("external-sdk/licenses");
    std::fs::create_dir_all(&managed).unwrap();
    std::fs::create_dir_all(&external).unwrap();
    let source_body = format!("{SHARED}\n{NEW}\n");
    std::fs::write(managed.join(LICENSE), &source_body).unwrap();
    let shared_upper = SHARED.to_ascii_uppercase();
    let target_record = external.join(LICENSE);
    let target_body = format!("{PREVIOUS}\n{shared_upper}\n");
    std::fs::write(&target_record, &target_body).unwrap();
    let original_record = root.join("original-license-record");
    std::fs::hard_link(&target_record, &original_record).unwrap();
    let preview_body = b"3333333333333333333333333333333333333333\r\n";
    std::fs::write(external.join(PREVIEW), preview_body).unwrap();

    let expected = format!("{PREVIOUS}\n{shared_upper}\n{NEW}\n");
    for _ in 0..2 {
        let output = run_isolated(
            root,
            &[
                "android",
                "licenses",
                "export",
                "--sdk-root",
                "external-sdk",
            ],
        );
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("exported 1 license record(s)"));
        assert_eq!(std::fs::read(&target_record).unwrap(), expected.as_bytes());
        assert_eq!(
            std::fs::read(&original_record).unwrap(),
            target_body.as_bytes(),
            "export rewrote the original license file"
        );
        assert_eq!(std::fs::read(external.join(PREVIEW)).unwrap(), preview_body);
        assert_eq!(
            std::fs::read(managed.join(LICENSE)).unwrap(),
            source_body.as_bytes()
        );
    }

    let output = run_isolated(
        root,
        &["android", "licenses", "export", "--sdk-root", "empty-sdk"],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read(root.join("empty-sdk/licenses").join(LICENSE)).unwrap(),
        source_body.as_bytes()
    );
    assert_eq!(
        std::fs::read(managed.join(LICENSE)).unwrap(),
        source_body.as_bytes()
    );
}

#[test]
fn android_license_export_skips_managed_root_and_directory_aliases() {
    const NO_EXPORT: &str = "destination is the managed Android SDK, so no export is needed";

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let managed = root.join("installs/android-sdk");
    let licenses = managed.join("licenses");
    std::fs::create_dir_all(&licenses).unwrap();
    let record = licenses.join("android-sdk-license");
    let body = b"\n1111111111111111111111111111111111111111\r\n";
    std::fs::write(&record, body).unwrap();
    let original_time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    std::fs::File::options()
        .write(true)
        .open(&record)
        .unwrap()
        .set_modified(original_time)
        .unwrap();

    let alias = root.join("sdk-alias");
    let external = root.join("external-sdk");
    std::fs::create_dir(&external).unwrap();
    osdk_core::store::dirlink::create(&managed, &alias).unwrap();
    osdk_core::store::dirlink::create(&licenses, &external.join("licenses")).unwrap();
    for destination in [
        managed.to_str().unwrap(),
        "installs/android-sdk",
        "sdk-alias",
        "external-sdk",
    ] {
        let output = run_isolated(
            root,
            &["android", "licenses", "export", "--sdk-root", destination],
        );
        assert!(output.status.success(), "{destination}: {output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), NO_EXPORT);
        assert_eq!(std::fs::read(&record).unwrap(), body);
        assert_eq!(
            std::fs::metadata(&record).unwrap().modified().unwrap(),
            original_time
        );
    }
    osdk_core::store::dirlink::remove(&external.join("licenses")).unwrap();
    osdk_core::store::dirlink::remove(&alias).unwrap();
}

#[test]
fn config_warnings_distinguish_unknown_keys_from_sections() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("osdk.toml"),
        r#"
magic = "private-value"
"https://private-value@example.org/" = true
[toolz]
node = "20"
"#,
    )
    .unwrap();

    let output = run_isolated(temp.path(), &["config", "list"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("`magic` is not an osdk config key"),
        "{stderr}"
    );
    assert!(
        stderr.contains("`toolz` is not an osdk config section"),
        "{stderr}"
    );
    assert!(stderr.contains("did you mean `tools`?"), "{stderr}");
    assert!(!stderr.contains("private-value"), "{stderr}");

    let denied = run_isolated(temp.path(), &["--offline", "deps", "--list"]);
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert_eq!(denied.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("  magic -- "), "{stderr}");
    assert!(stderr.contains("  <redacted> -- "), "{stderr}");
    assert!(!stderr.contains("private-value"), "{stderr}");
}

#[test]
fn config_list_uses_only_isolated_directories() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(temp.path(), &["config", "list"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    for directory in ["data", "cache", "store", "installs"] {
        assert!(
            stdout.contains(&temp.path().join(directory).display().to_string()),
            "missing {directory} in output: {stdout}"
        );
    }
    assert!(!stdout.contains("/.local/share/osdk"));
    assert!(!stdout.contains("/.cache/osdk"));
    assert!(
        stdout.contains("registries.npm.urls = built-in (npmjs + npmmirror)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("registries.npm.probe_timeout_ms = 1500"),
        "{stdout}"
    );
}

/// `sources.probe_timeout_ms` is reachable through `osdk config` end to end.
///
/// It lives in the `[sources]` table, not `[settings]`, so three read paths had
/// to learn it; a whitelist entry alone would have written it and then answered
/// `unknown setting` on read. The global scope is used deliberately: a project
/// `[sources]` table is gated by trust, while the user-global file never is, so
/// this exercises the round trip without a trust decision entering the test.
#[test]
fn sources_probe_timeout_round_trips_through_config_commands() {
    let temp = tempfile::tempdir().unwrap();

    let default = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.probe_timeout_ms"],
    );
    assert!(
        default.status.success(),
        "{}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert_eq!(String::from_utf8(default.stdout).unwrap().trim(), "1500");
    let model_default = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.model_probe_timeout_ms"],
    );
    assert!(model_default.status.success(), "{model_default:?}");
    assert_eq!(
        String::from_utf8(model_default.stdout).unwrap().trim(),
        "8000"
    );

    let attempts_default = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.model_download_attempts"],
    );
    assert_eq!(
        String::from_utf8(attempts_default.stdout).unwrap().trim(),
        "6"
    );
    let retry_base_default = run_isolated(
        temp.path(),
        &[
            "config",
            "get",
            "-g",
            "sources.model_download_retry_base_ms",
        ],
    );
    assert_eq!(
        String::from_utf8(retry_base_default.stdout).unwrap().trim(),
        "1000"
    );
    let attempts_set = run_isolated(
        temp.path(),
        &[
            "config",
            "set",
            "-g",
            "sources.model_download_attempts",
            "8",
        ],
    );
    assert!(attempts_set.status.success(), "{attempts_set:?}");
    let attempts_read = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.model_download_attempts"],
    );
    assert_eq!(String::from_utf8(attempts_read.stdout).unwrap().trim(), "8");

    // model_jobs bounds how many models `model sync` downloads at once; default 2,
    // settable, and rejected at zero like the other concurrency knob.
    let model_jobs_default =
        run_isolated(temp.path(), &["config", "get", "-g", "sources.model_jobs"]);
    assert_eq!(
        String::from_utf8(model_jobs_default.stdout).unwrap().trim(),
        "2"
    );
    let model_jobs_set = run_isolated(
        temp.path(),
        &["config", "set", "-g", "sources.model_jobs", "3"],
    );
    assert!(model_jobs_set.status.success(), "{model_jobs_set:?}");
    let model_jobs_read = run_isolated(temp.path(), &["config", "get", "-g", "sources.model_jobs"]);
    assert_eq!(
        String::from_utf8(model_jobs_read.stdout).unwrap().trim(),
        "3"
    );
    let model_jobs_zero = run_isolated(
        temp.path(),
        &["config", "set", "-g", "sources.model_jobs", "0"],
    );
    assert!(
        !model_jobs_zero.status.success(),
        "zero model_jobs stalls sync"
    );

    // model_read_timeout_ms: the no-progress timeout for model downloads (bug
    // 007). Default 60s, settable, and rejected at zero like the other knobs.
    let read_timeout_default = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.model_read_timeout_ms"],
    );
    assert_eq!(
        String::from_utf8(read_timeout_default.stdout)
            .unwrap()
            .trim(),
        "60000"
    );
    let read_timeout_set = run_isolated(
        temp.path(),
        &[
            "config",
            "set",
            "-g",
            "sources.model_read_timeout_ms",
            "30000",
        ],
    );
    assert!(read_timeout_set.status.success(), "{read_timeout_set:?}");
    let read_timeout_read = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.model_read_timeout_ms"],
    );
    assert_eq!(
        String::from_utf8(read_timeout_read.stdout).unwrap().trim(),
        "30000"
    );
    let read_timeout_zero = run_isolated(
        temp.path(),
        &["config", "set", "-g", "sources.model_read_timeout_ms", "0"],
    );
    assert!(
        !read_timeout_zero.status.success(),
        "zero read timeout would disable the stall guard"
    );

    let model_set = run_isolated(
        temp.path(),
        &[
            "config",
            "set",
            "-g",
            "sources.model_probe_timeout_ms",
            "12000",
        ],
    );
    assert!(model_set.status.success(), "{model_set:?}");
    let model_read = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.model_probe_timeout_ms"],
    );
    assert_eq!(
        String::from_utf8(model_read.stdout).unwrap().trim(),
        "12000"
    );

    let set = run_isolated(
        temp.path(),
        &["config", "set", "-g", "sources.probe_timeout_ms", "4000"],
    );
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );

    // Read the artifact, not the echoed value: a write that lands somewhere the
    // loader ignores would still print success. The user-global file is
    // `<config dir>/config.toml` (Dirs::user_config_file).
    let user_config = temp.path().join("config").join("config.toml");
    let body = std::fs::read_to_string(&user_config).unwrap_or_else(|error| {
        panic!("missing user config at {}: {error}", user_config.display())
    });
    assert!(body.contains("[sources]"), "config body was: {body}");
    assert!(
        body.contains("probe_timeout_ms = 4000"),
        "config body was: {body}"
    );

    let read = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.probe_timeout_ms"],
    );
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert_eq!(String::from_utf8(read.stdout).unwrap().trim(), "4000");

    // Validation: PositiveInt must reject zero.
    let zero = run_isolated(
        temp.path(),
        &["config", "set", "-g", "sources.probe_timeout_ms", "0"],
    );
    assert!(!zero.status.success());
    assert!(
        String::from_utf8_lossy(&zero.stderr).contains("at least 1"),
        "{}",
        String::from_utf8_lossy(&zero.stderr)
    );

    // And unset restores the default.
    let unset = run_isolated(
        temp.path(),
        &["config", "unset", "-g", "sources.probe_timeout_ms"],
    );
    assert!(
        unset.status.success(),
        "{}",
        String::from_utf8_lossy(&unset.stderr)
    );
    let back = run_isolated(
        temp.path(),
        &["config", "get", "-g", "sources.probe_timeout_ms"],
    );
    assert_eq!(String::from_utf8(back.stdout).unwrap().trim(), "1500");
}

#[test]
fn attestation_policy_cli_override_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(
        temp.path(),
        &["--attestations", "required", "config", "list"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8(output.stdout)
        .unwrap()
        .contains("attestations = required"));
}

/// Variables `hook-env --shell bash` exports, minus the hook's own bookkeeping.
fn hook_env_exports(root: &Path) -> std::collections::BTreeMap<String, String> {
    let hook = run_isolated(root, &["hook-env", "--shell", "bash"]);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    String::from_utf8(hook.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("export "))
        .filter_map(|assignment| assignment.split_once('='))
        .filter(|(key, _)| *key != "PATH" && !key.starts_with("OSDK_"))
        .map(|(key, value)| (key.to_string(), value.trim_matches('\'').to_string()))
        .collect()
}

/// `osdk env` is the activated environment for callers without a hook, so its
/// variables are checked against what `hook-env` itself exports rather than a
/// list written down here: a layer dropped from one of them fails this test.
#[test]
fn env_prints_the_activated_environment_in_every_format() {
    let temporary = tempfile::tempdir().unwrap();
    let enabled = run_isolated(temporary.path(), &["model", "env", "enable", "huggingface"]);
    assert!(
        enabled.status.success(),
        "{}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    let expected = hook_env_exports(temporary.path());
    assert!(expected.contains_key("HF_ENDPOINT"), "{expected:?}");

    let json = run_isolated(temporary.path(), &["env", "--format", "json"]);
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let json: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(&json.stdout).unwrap();
    for (key, value) in &expected {
        assert_eq!(json.get(key), Some(value), "json lost `{key}`: {json:?}");
    }
    assert!(json.contains_key("PATH"), "{json:?}");

    let dotenv = run_isolated(temporary.path(), &["env"]);
    assert!(
        dotenv.status.success(),
        "{}",
        String::from_utf8_lossy(&dotenv.stderr)
    );
    let dotenv = String::from_utf8(dotenv.stdout).unwrap();
    for (key, value) in &expected {
        // Unquoted: `docker --env-file` would keep quotes as part of the value.
        assert!(
            dotenv.contains(&format!("\n{key}={value}\n"))
                || dotenv.starts_with(&format!("{key}={value}\n")),
            "{dotenv}"
        );
    }

    let bash = run_isolated(temporary.path(), &["env", "--format", "bash"]);
    let bash = String::from_utf8(bash.stdout).unwrap();
    assert!(
        bash.contains(&format!("export HF_ENDPOINT='{}'", expected["HF_ENDPOINT"])),
        "{bash}"
    );

    for output in [
        &json.keys().cloned().collect::<Vec<_>>().join("\n"),
        &dotenv,
        &bash,
    ] {
        assert!(
            !output.contains("OSDK_ORIG") && !output.contains("OSDK_MANAGED_ENV"),
            "a one-shot environment must not carry activation bookkeeping: {output}"
        );
    }
}

/// A file format cannot say "prepend to PATH", so it spells PATH out -- and
/// must build it on the PATH from before an outer activation, or the other
/// directory's tools would be written into the file for good.
#[test]
fn env_file_formats_build_path_on_the_pre_activation_path() {
    let temporary = tempfile::tempdir().unwrap();
    let original = temporary.path().join("original-bin");
    let stale = temporary.path().join("stale-activation-bin");
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["env", "--format", "json"],
        &[
            ("PATH", &stale.display().to_string()),
            ("OSDK_ORIGINAL_PATH_SET", "1"),
            ("OSDK_ORIGINAL_PATH", &original.display().to_string()),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let vars: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(&output.stdout).unwrap();
    let path: Vec<PathBuf> = std::env::split_paths(&vars["PATH"]).collect();
    assert!(path.contains(&original), "{path:?}");
    assert!(!path.contains(&stale), "{path:?}");
}

/// The same, for a session activated by the current hook: it records only the
/// entries it added, so a directory prepended afterwards (a venv, an IDE's
/// tool dir) is part of the base and stays in the file.
#[test]
fn env_file_formats_keep_entries_added_after_activation() {
    let temporary = tempfile::tempdir().unwrap();
    let later = temporary.path().join("venv-bin");
    let added = temporary.path().join("other-project-bin");
    let original = temporary.path().join("original-bin");
    let path = std::env::join_paths([&later, &added, &original]).unwrap();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["env", "--format", "json"],
        &[
            ("PATH", &path.to_string_lossy()),
            ("OSDK_ADDED_PATH", &added.display().to_string()),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let vars: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(&output.stdout).unwrap();
    let path: Vec<PathBuf> = std::env::split_paths(&vars["PATH"]).collect();
    assert!(path.contains(&later), "{path:?}");
    assert!(path.contains(&original), "{path:?}");
    assert!(!path.contains(&added), "{path:?}");
}

/// A shell the test can ask to print one variable, found on the host.
fn print_variable_command(name: &str) -> (String, Vec<String>, Vec<(&'static str, String)>) {
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        (
            "cmd".into(),
            vec!["/D".into(), "/C".into(), format!("echo [%{name}%]")],
            vec![("PATH", format!(r"{root}\System32")), ("SystemRoot", root)],
        )
    }
    #[cfg(not(windows))]
    {
        (
            "sh".into(),
            vec!["-c".into(), format!("echo \"[${name}]\"")],
            vec![("PATH", "/usr/bin:/bin".into())],
        )
    }
}

#[cfg(feature = "scripts")]
#[test]
fn nested_java_tasks_preserve_the_callers_home_and_explicit_overrides() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let a = root.join("A");
    let b = root.join("B");
    let jdk = root.join("installs").join("java").join("21.0.1");
    for dir in [&a, &b, &jdk.join("bin")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(jdk.join(".osdk-complete"), "").unwrap();
    let binary = osdk();
    let home = if cfg!(windows) {
        "Java_Home"
    } else {
        "JAVA_HOME"
    };
    let marker = if cfg!(windows) {
        "Osdk_Managed_Env"
    } else {
        "OSDK_MANAGED_ENV"
    };
    std::fs::write(a.join("osdk.toml"), format!(r#"
[tools]
java = "21.0.1"
[tasks.outer]
dir = "../B"
run = [{{ argv = [{binary:?}, "--offline", "run", "probe"] }}]
[tasks.explicit]
dir = "../B"
env = {{ {home} = "from-task" }}
run = [{{ argv = [{binary:?}, "--offline", "run", "probe"] }}]
[tasks.forged]
dir = "../B"
env = {{ {marker} = "JAVA_HOME", OSDK_ORIG_JAVA_HOME = "forged", OSDK_ORIG_JAVA_HOME_PRESENT = "1", OSDK_ORIG_JAVA_HOME_SET = "1" }}
run = [{{ argv = [{binary:?}, "--offline", "run", "probe"] }}]
[tasks.script]
lua = '''
local original = env("OSDK_ORIG_JAVA_HOME")
local result = exec {{ env("TEST_OSDK"), "--offline", "run", "probe", cwd = "../B",
  env = {{ {home} = "from-lua", {marker} = "JAVA_HOME", OSDK_ORIG_JAVA_HOME = "forged", OSDK_ORIG_JAVA_HOME_PRESENT = "1" }} }}
assert(result.success, result.stderr)
assert(env("OSDK_ORIG_JAVA_HOME") == original)
assert(env("JAVA_HOME") == env("TEST_JDK"))
'''
[tasks.inside]
lua = '''
assert(os.getenv("JAVA_HOME") == env("TEST_JDK"))
assert(("," .. env("OSDK_MANAGED_ENV") .. ","):find(",JAVA_HOME,", 1, true))
assert(env("OSDK_ORIG_JAVA_HOME_SET") == "1")
assert(env("OSDK_ORIG_JAVA_HOME_PRESENT") == (env("EXPECTED") and "1" or "0"))
assert(env("OSDK_ORIG_JAVA_HOME") == env("EXPECTED"))
'''
"#)).unwrap();
    std::fs::write(
        b.join("osdk.toml"),
        r#"
[tasks.probe]
lua = '''
assert(env("JAVA_HOME") == env("EXPECTED"), "unexpected B home: " .. tostring(env("JAVA_HOME")))
assert(not env("OSDK_ORIG_JAVA_HOME_SET"))
assert(not ("," .. (env("OSDK_MANAGED_ENV") or "") .. ","):find(",JAVA_HOME,", 1, true))
local result = exec { env("TEST_OSDK"), "--offline", "run", "inside", cwd = "../A" }
assert(result.success, result.stderr)
'''
"#,
    )
    .unwrap();
    for (task, activated, original, expected) in [
        ("outer", false, None, None),
        ("outer", false, Some(""), Some("")),
        ("outer", false, Some("user"), Some("user")),
        ("outer", true, Some("user"), Some("user")),
        ("explicit", true, Some("user"), Some("from-task")),
        ("forged", false, Some("user"), Some("user")),
        ("script", false, None, Some("from-lua")),
        ("script", true, Some("user"), Some("from-lua")),
    ] {
        let mut vars = vec![
            ("TEST_OSDK", binary.to_str().unwrap()),
            ("TEST_JDK", jdk.to_str().unwrap()),
        ];
        if let Some(expected) = expected {
            vars.push(("EXPECTED", expected));
        }
        if activated {
            vars.extend([
                ("JAVA_HOME", "another-project"),
                ("OSDK_MANAGED_ENV", "JAVA_HOME"),
                ("OSDK_ORIG_JAVA_HOME", original.unwrap()),
                ("OSDK_ORIG_JAVA_HOME_SET", "1"),
                ("OSDK_ORIG_JAVA_HOME_PRESENT", "1"),
            ]);
        } else if let Some(original) = original {
            vars.push(("JAVA_HOME", original));
        }
        let out = run_isolated_in_with_env(root, &a, &["--offline", "run", task], &vars);
        assert!(
            out.status.success(),
            "{task} active={activated} original={original:?}: {out:?}"
        );
    }
}

#[test]
fn task_environment_restores_and_unsets_values_from_an_outer_activation() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let argv = |key| {
        let (program, args, _) = print_variable_command(key);
        std::iter::once(program)
            .chain(args)
            .map(|s| format!("{s:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let home = argv("JAVA_HOME");
    let saved = argv("RESTORED");
    let shell = if cfg!(windows) {
        "echo shell=[%RESTORED%]"
    } else {
        "echo shell=[$RESTORED]"
    };
    let binary = osdk();
    std::fs::write(
        root.join("osdk.toml"),
        format!(
            r#"[tasks.show]
run = [{{argv=[{home}]}}, {{argv=[{saved}]}}, "{shell}"]
[tasks.override]
env = {{ JAVA_HOME = 'task-home', RESTORED = 'task-value' }}
run = [{{argv=[{home}]}}, {{argv=[{binary:?}, "--offline", "exec", "--no-deps", "--", {saved}]}}]
"#,
        ),
    )
    .unwrap();
    let (_, _, host) = print_variable_command("JAVA_HOME");
    let mut vars: Vec<_> = host.iter().map(|(k, v)| (*k, v.as_str())).collect();
    vars.extend([
        ("OSDK_MANAGED_ENV", "JAVA_HOME,RESTORED"),
        ("JAVA_HOME", "old-home"),
        ("OSDK_ORIG_JAVA_HOME_PRESENT", "0"),
        ("OSDK_ORIG_JAVA_HOME_SET", "1"),
        ("RESTORED", "old-value"),
        ("OSDK_ORIG_RESTORED", "user-value"),
        ("OSDK_ORIG_RESTORED_PRESENT", "1"),
        ("OSDK_ORIG_RESTORED_SET", "1"),
        ("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()),
    ]);
    let run = |task| {
        let out =
            run_isolated_in_with_env(root, root, &["--offline", "run", "--no-deps", task], &vars);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let shown = run("show");
    assert!(!shown.contains("old-home"), "{shown}");
    assert!(shown.contains("shell=[user-value]"), "{shown}");
    assert_eq!(shown.matches("[user-value]").count(), 2, "{shown}");
    let overridden = run("override");
    assert!(
        overridden.contains("[task-home]") && overridden.contains("[task-value]"),
        "{overridden}"
    );
}

#[cfg(feature = "scripts")]
#[test]
fn task_environment_agrees_across_lua_readers_and_children() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    std::fs::write(root.join("osdk.toml"), r#"
[tasks.check]
env = { TASK_VALUE = 'from-task' }
lua = '''
local name = platform.windows and 'task_value' or 'TASK_VALUE'
local home = platform.windows and 'Java_Home' or 'JAVA_HOME'
for _, get in ipairs({env, osdk.env, os.getenv}) do
  assert(get(home) == nil)
  assert(get("RESTORED") == "user-value")
  assert(get(name) == "from-task")
  assert(get("GOPROXY") == "direct")
  assert(get("OSDK_APPLIED_GOPROXY") == nil)
  assert(get("OSDK_MANAGED_ENV") == "CARGO_HOME")
  assert(get("OSDK_ORIG_JAVA_HOME_SET") == nil)
  assert(get("OSDK_ORIG_CARGO_HOME") == "user-cargo")
end
local command = platform.windows and 'echo [%RESTORED%][%TASK_VALUE%]' or 'echo "[$RESTORED][$TASK_VALUE]"'
assert(exec { command = command }.stdout:find("[user-value][from-task]", 1, true))
local custom = { [name] = "custom" }
assert(exec { command = command, env = custom }.stdout:find("[user-value][custom]", 1, true))
'''
"#).unwrap();
    let (_, _, host) = print_variable_command("JAVA_HOME");
    let mut vars: Vec<_> = host.iter().map(|(k, v)| (*k, v.as_str())).collect();
    vars.extend([
        (
            "OSDK_MANAGED_ENV",
            "JAVA_HOME,RESTORED,TASK_VALUE,GOPROXY,CARGO_HOME",
        ),
        ("JAVA_HOME", "old-home"),
        ("OSDK_ORIG_JAVA_HOME_SET", "1"),
        ("RESTORED", "old-value"),
        ("OSDK_ORIG_RESTORED", "user-value"),
        ("OSDK_ORIG_RESTORED_PRESENT", "1"),
        ("TASK_VALUE", "old-task"),
        ("GOPROXY", "direct"),
        ("OSDK_APPLIED_GOPROXY", "off"),
        ("CARGO_HOME", "old-cargo"),
        ("OSDK_ORIG_CARGO_HOME", "user-cargo"),
        ("OSDK_ORIG_CARGO_HOME_SET", "1"),
        ("OSDK_ORIG_CARGO_HOME_PRESENT", "1"),
        ("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()),
    ]);
    let out = run_isolated_in_with_env(
        root,
        root,
        &["--offline", "run", "--no-deps", "check"],
        &vars,
    );
    assert!(out.status.success(), "{out:?}");
}

#[cfg(feature = "scripts")]
#[test]
fn task_environment_lua_path_override_replaces_the_managed_prefix() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let custom = root.join("custom tools");
    std::fs::create_dir(&custom).unwrap();
    let tool = format!("fixture-tool{}", std::env::consts::EXE_SUFFIX);
    #[cfg(unix)]
    write_executable(&custom.join(&tool), "#!/bin/sh\nexit 0\n");
    #[cfg(windows)]
    std::fs::write(custom.join(&tool), "fixture").unwrap();

    let install = root.join("installs").join("node").join("22.0.0");
    let bin = if cfg!(windows) {
        install.clone()
    } else {
        install.join("bin")
    };
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    let (_, _, host) = print_variable_command("PATH");
    let custom_path =
        std::env::join_paths(std::iter::once(custom).chain(std::env::split_paths(&host[0].1)))
            .unwrap();
    let path_key = if cfg!(windows) { "Path" } else { "PATH" };
    let ordinary_key = if cfg!(windows) { "OTHER" } else { "Path" };
    let record = if cfg!(windows) {
        "Osdk_Added_Path"
    } else {
        "OSDK_ADDED_PATH"
    };
    std::fs::write(
        root.join("osdk.toml"),
        format!(
            r#"
[tools]
node = "22.0.0"
[tasks.control]
env = {{ {ordinary_key} = "ordinary" }}
lua = '''
assert(env("OSDK_ADDED_PATH") == env("EXPECTED_BIN"))
assert(env("PATH"):find(env("EXPECTED_BIN"), 1, true) == 1)
assert(which("{tool}") == nil)
'''
[tasks.custom]
env = {{ {path_key} = {custom_path:?}, {record} = "stale" }}
lua = '''
local expected = env("EXPECTED_PATH")
assert(env("PATH") == expected, env("PATH"))
assert(os.getenv("{path_key}") == expected)
assert(which("{tool}"))
assert(env("OSDK_ADDED_PATH") == nil)
assert(os.getenv("OSDK_ADDED_PATH_MATCH") == nil)
local show = platform.windows and "echo [%PATH%] & if defined OSDK_ADDED_PATH echo leaked"
  or 'echo "[$PATH]"; if test -n "$OSDK_ADDED_PATH"; then echo leaked; fi'
local out = exec {{ command = show, check = true }}.stdout
assert(out:find("[" .. expected .. "]", 1, true) and not out:find("leaked"), out)
'''
"#
        ),
    )
    .unwrap();
    let mut vars: Vec<_> = host.iter().map(|(k, v)| (*k, v.as_str())).collect();
    vars.extend([
        ("OSDK_ADDED_PATH", "outer"),
        ("OSDK_ADDED_PATH_MATCH", "1/1"),
        ("EXPECTED_BIN", bin.to_str().unwrap()),
        ("EXPECTED_PATH", custom_path.to_str().unwrap()),
        ("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()),
    ]);
    for name in ["control", "custom"] {
        let out =
            run_isolated_in_with_env(root, root, &["--offline", "run", "--no-deps", name], &vars);
        assert!(out.status.success(), "{name}: {out:?}");
    }
}

/// A task gets the directory's activation on top of the PATH it was given --
/// without the entries an outer activation added. Started from a shell whose
/// hook had activated something else, those entries used to stay in the
/// task's PATH, behind the task's own.
#[test]
fn task_path_drops_entries_an_outer_activation_added() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let (program, args, mut env) = print_variable_command("PATH");
    let argv = std::iter::once(program)
        .chain(args)
        .map(|arg| format!("{arg:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        project.join("osdk.toml"),
        format!("[tasks.show]\nrun = [{{ argv = [{argv}] }}]\n"),
    )
    .unwrap();
    let stale = temporary.path().join("stale-activation-bin");
    let kept = temporary.path().join("venv-bin");
    // The helper's PATH may already hold several entries (`/usr/bin:/bin`).
    let path = std::env::join_paths(
        [kept.clone(), stale.clone()]
            .into_iter()
            .chain(std::env::split_paths(&env[0].1)),
    )
    .unwrap();
    env[0].1 = path.to_string_lossy().into_owned();
    let trusted = project.to_string_lossy().into_owned();
    let added = stale.display().to_string();
    let mut vars: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    vars.push(("OSDK_ADDED_PATH", &added));
    vars.push(("OSDK_TRUSTED_CONFIG_PATHS", &trusted));
    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["--offline", "run", "--no-deps", "show"],
        &vars,
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains(&kept.display().to_string()), "{stdout}");
    assert!(!stdout.contains(&added), "{stdout}");
}

#[cfg(unix)]
#[test]
fn bash_activation_preserves_existing_shims_on_deactivation_and_refresh() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let (project_a, project_b) = activation_go_projects(root);

    let shims = root.join("data/shims");
    let original = std::env::join_paths([
        root.join("left"),
        shims.clone(),
        root.join("middle"),
        shims,
        root.join("right"),
    ])
    .unwrap();
    let program = r#"
set -eu
osdk=$1
shims="$OSDK_DATA_DIR/shims"
go_bin="$OSDK_INSTALL_DIR/go/1.22.5/bin"
original=$PATH
test "$(command -v go)" = "$shims/go"
test "$(go version)" = osdk-trial-go-1.22.5

# With an unwritable TMPDIR Bash can fall back to /tmp. Block temporary
# writes in that directory too, without requiring a read-only mount.
temp_limit=$(ulimit -Sf)
limit_temp_writes() {
  if [ "${TMPDIR-}" = /proc ]; then
    trap '' XFSZ
    ulimit -Sf 0
  fi
}
limit_temp_writes
eval "$("$osdk" --offline activate bash)"
test "$PATH" = "$shims:$go_bin:$original"
test "$OSDK_ADDED_PATH" = "$shims:$go_bin"
test "$OSDK_ADDED_PATH_MATCH" = 1/1
test "$(command -v go)" = "$shims/go"
_osdk_hook
_osdk_hook
test "$PATH" = "$shims:$go_bin:$original"
test "$OSDK_ADDED_PATH_MATCH" = 1/1

if [ "$2" = deactivate ]; then
  eval "$("$osdk" deactivate bash)"
  hash -r
  test "$(go version)" = osdk-trial-go-1.22.5
else
  if [ "${TMPDIR-}" = /proc ]; then ulimit -Sf "$temp_limit"; fi
  cd ../B
  # Run as children of the still-activated shell, before the first B prompt.
  "$osdk" --offline env --format json > path.json
  "$osdk" --offline env --format dotenv > path.env
  "$osdk" --offline exec --no-deps -- /bin/sh -c 'printf "%s" "$PATH"' > path.exec
  "$osdk" --offline run --no-deps show-path > path.run
  limit_temp_writes
  _osdk_hook
  _osdk_hook
fi
printf 'PATH=%s\n' "$PATH"
test "$PATH" = "$original"
test "$(command -v go)" = "$shims/go"
test -z "${OSDK_ADDED_PATH+x}${OSDK_ADDED_PATH_MATCH+x}"
"#;
    for trigger in ["deactivate", "refresh"] {
        let bash = activation_test_shell("bash").expect("Bash required for activation");
        let mut bash = isolated_command(root, &project_a, &bash);
        bash.args(["--noprofile", "--norc", "-c", program, "test"])
            .arg(osdk())
            .arg(trigger)
            .env("PATH", &original)
            .env("OSDK_OFFLINE", "true")
            .env("OSDK_TRUSTED_CONFIG_PATHS", &project_b);
        // Bash 5.0 uses temporary files for here-strings even with a short
        // PATH. Linux's /proc rules out creating one, including as root.
        if cfg!(target_os = "linux") {
            bash.env("BASH_COMPAT", "5.0").env("TMPDIR", "/proc");
        }
        let output = run_with_timeout(bash, ISOLATED_COMMAND_TIMEOUT);
        assert!(
            output.status.success(),
            "{trigger}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let read = |name| std::fs::read_to_string(project_b.join(name)).unwrap();
    let json: serde_json::Value = serde_json::from_str(&read("path.json")).unwrap();
    let original = original.to_str().unwrap();
    assert_eq!(json["PATH"].as_str(), Some(original));
    let dotenv = read("path.env");
    assert_eq!(
        dotenv.lines().find_map(|line| line.strip_prefix("PATH=")),
        Some(original)
    );
    assert_eq!(read("path.exec"), original);
    assert_eq!(read("path.run"), original);
}

#[cfg(unix)]
fn activation_go_projects(root: &Path) -> (PathBuf, PathBuf) {
    let project_a = root.join("A");
    let project_b = root.join("B");
    for project in [&project_a, &project_b] {
        std::fs::create_dir(project).unwrap();
    }
    std::fs::write(project_a.join("osdk.toml"), "[tools]\ngo = \"1.22.5\"\n").unwrap();
    std::fs::write(
        project_b.join("osdk.toml"),
        r#"[tasks.show-path]
run = [{ argv = ["/bin/sh", "-c", 'printf "%s" "$PATH"'] }]
"#,
    )
    .unwrap();
    let install = root.join("installs/go/1.22.5");
    write_executable(
        &install.join("bin/go"),
        "#!/bin/sh\nprintf 'osdk-trial-go-1.22.5\\n'\n",
    );
    std::fs::write(install.join(".osdk-complete"), "").unwrap();

    let reshim = run_isolated_in(root, &project_a, &["--offline", "reshim"]);
    assert!(
        reshim.status.success(),
        "{}",
        String::from_utf8_lossy(&reshim.stderr)
    );

    (project_a, project_b)
}

#[cfg(unix)]
fn activation_test_shell(name: &str) -> Option<PathBuf> {
    std::env::var_os(format!("OSDK_TEST_{}", name.to_ascii_uppercase()))
        .map(PathBuf::from)
        .or_else(|| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
}

#[cfg(unix)]
#[test]
fn zsh_activation_restores_unique_path_for_shells_and_native_children() {
    let Some(zsh) = activation_test_shell("zsh") else {
        eprintln!("skipping Zsh: not available");
        return;
    };

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let (project_a, project_b) = activation_go_projects(root);
    let program = r#"
set -e
osdk=$1 root=$2 variant=$3 action=$4
shims="$OSDK_DATA_DIR/shims"
go_bin="$OSDK_INSTALL_DIR/go/1.22.5/bin"
left="$root/left" right="$root/right" extra="$root/extra" tail="$root/tail"
if [ "$variant" = scalar ]; then
  typeset -U PATH
  path=("$left" "$shims" "$right" "$shims" "$left" "" "")
  active="$shims:$go_bin:$left:$right:"
elif [ "$variant" = scalar-remove-middle ]; then
  typeset -U PATH
  path=("$left" "$shims" "$root/middle" "$right" "$root/middle")
  active="$shims:$go_bin:$left:$root/middle:$right"
else
  typeset -U PATH path
  PATH="$left:$shims:$right"
  active="$shims:$go_bin:$left:$right"
fi
original=$PATH
test "$(command -v go)" = "$shims/go"
eval "$("$osdk" --offline activate zsh)"
test "$PATH" = "$active"
test "$OSDK_ADDED_PATH" = "$shims:$go_bin"
test "$OSDK_ADDED_PATH_MATCH" = 1/1
test "$(command -v go)" = "$shims/go"
test "$(go version)" = osdk-trial-go-1.22.5
_osdk_hook
_osdk_hook
test "$PATH" = "$active"

case $variant in
  scalar-remove-middle)
    path=( "${(@)path:#$root/middle}" )
    original="$left:$shims:$right"
    ;;
  adjacent)
    # Delete the previous anchor, while also adding entries on both sides.
    PATH="$extra:$shims:$go_bin:$right:$tail"
    original="$extra:$shims:$right:$tail"
    ;;
  bash)
    "$5" --noprofile --norc -e -c '
      osdk=$1 left=$2 shims=$3 right=$4 action=$5
      eval "$("$osdk" deactivate bash)"
      printf "%s" "$PATH" > child-deactivated
      PATH="$left:$right"
      eval "$("$osdk" --offline activate bash)"
      cd ../B
      "$osdk" --offline env --format json > path.json
      if [ "$action" = deactivate ]; then
        eval "$("$osdk" deactivate bash)"
      else
        _osdk_hook
      fi
      printf "%s" "$PATH" > path.shell
      test -z "${OSDK_ZSH_PATH_MOVED+x}"
    ' test "$osdk" "$left" "$shims" "$right" "$action"
    exit
    ;;
esac

# Check native consumers in B before any hook has refreshed the shell.
(
  cd ../B
  "$osdk" --offline env --format json > path.json
  "$osdk" --offline env --format dotenv > path.env
  "$osdk" --offline exec --no-deps -- /bin/sh -c 'printf "%s" "$PATH"' > path.exec
  "$osdk" --offline run --no-deps show-path > path.run
)
if [ "$action" = deactivate ]; then
  eval "$("$osdk" deactivate zsh)"
  eval "$("$osdk" deactivate zsh)"
  test "$(go version)" = osdk-trial-go-1.22.5
else
  cd ../B
  _osdk_hook
  _osdk_hook
fi
printf "%s" "$PATH" > "$root/B/path.shell"
test "$PATH" = "$original"
test "$(command -v go)" = "$shims/go"
test -z "${OSDK_ADDED_PATH+x}${OSDK_ADDED_PATH_MATCH+x}${OSDK_ZSH_PATH_MOVED+x}"
"#;

    let read = |name| std::fs::read_to_string(project_b.join(name)).unwrap();
    let path = |entries| {
        std::env::join_paths(entries)
            .unwrap()
            .into_string()
            .unwrap()
    };
    let left = root.join("left");
    let shims = root.join("data/shims");
    let right = root.join("right");
    for (variant, expected) in [
        (
            "both",
            path(vec![left.clone(), shims.clone(), right.clone()]),
        ),
        (
            "adjacent",
            path(vec![
                root.join("extra"),
                shims.clone(),
                right.clone(),
                root.join("tail"),
            ]),
        ),
        (
            "scalar",
            path(vec![
                left.clone(),
                shims.clone(),
                right.clone(),
                shims.clone(),
                left.clone(),
                PathBuf::new(),
                PathBuf::new(),
            ]),
        ),
        (
            "scalar-remove-middle",
            path(vec![left.clone(), shims.clone(), right.clone()]),
        ),
        ("bash", path(vec![left.clone(), right.clone()])),
    ] {
        for action in ["deactivate", "refresh"] {
            let mut command = isolated_command(root, &project_a, &zsh);
            command
                .args(["-f", "-c", program, "test"])
                .arg(osdk())
                .arg(root)
                .args([variant, action])
                .arg(activation_test_shell("bash").expect("Bash required for handoff"))
                .env("OSDK_OFFLINE", "true")
                .env("OSDK_TRUSTED_CONFIG_PATHS", &project_b);
            let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
            assert!(
                output.status.success(),
                "{variant}/{action}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let json: serde_json::Value = serde_json::from_str(&read("path.json")).unwrap();
            assert_eq!(
                json["PATH"].as_str(),
                Some(expected.as_str()),
                "{variant}/{action} env"
            );
            assert_eq!(read("path.shell"), expected, "{variant}/{action} shell");
            if variant == "bash" {
                let stopped = std::fs::read_to_string(project_a.join("child-deactivated")).unwrap();
                assert_eq!(
                    stopped,
                    path(vec![left.clone(), shims.clone(), right.clone()])
                );
            } else {
                assert_eq!(
                    read("path.env")
                        .lines()
                        .find_map(|line| line.strip_prefix("PATH=")),
                    Some(expected.as_str()),
                    "{variant}/{action} dotenv"
                );
                assert_eq!(read("path.exec"), expected, "{variant}/{action} exec");
                assert_eq!(read("path.run"), expected, "{variant}/{action} task");
            }
        }
    }
    eprintln!("verified real Zsh unique PATH, native inheritance, and Bash child reactivation");
}

#[cfg(unix)]
#[test]
fn zsh_activation_path_handoff_preserves_shims_and_repetitions() {
    let Some(zsh) = activation_test_shell("zsh") else {
        eprintln!("skipping activation handoff: Zsh not available");
        return;
    };
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let (project, _) = activation_go_projects(root);
    let config = project.join("osdk.toml");
    let mut contents = std::fs::read_to_string(&config).unwrap();
    contents.push_str(
        r#"
[tasks.nested]
run = [{ argv = ["/bin/sh", "-c", 'cd ../B; "$OSDK_HANDOFF_CLI" --offline env --format json'] }]

[tasks.nested-lua]
lua = """
assert(os.getenv("OSDK_ZSH_PATH_MOVED") == nil)
local result = exec { "/bin/sh", "-c", 'cd ../B; "$OSDK_HANDOFF_CLI" --offline env --format json', check = true }
print(result.stdout)
"""
"#,
    );
    std::fs::write(config, contents).unwrap();

    let fish_program = r#"
set -l cli $argv[1]
set -l root $argv[2]
if test "$argv[4]" = child-remove-middle
    set -l middle_index (contains -i -- "$root/middle" $PATH); or exit 1
    set -e PATH[$middle_index]
    not contains -- "$root/middle" $PATH; or exit 1
end
if test "$argv[3]" = deactivate
    "$cli" deactivate fish | source; or exit 1
else
    if test "$argv[4]" = child-remove-middle
        cd "$root/B"; or exit 1
    end
    "$cli" --offline activate fish | source; or exit 1
    cd "$root/B"; or exit 1
    _osdk_hook; or exit 1
end
test (command -s go) = "$root/data/shims/go"; or exit 1
if test "$argv[4]" = child-remove-middle
    /bin/sh -ec 'cd "$1"; go version' test "$root/A"; or exit 1
end
set -q OSDK_ZSH_PATH_MOVED; and exit 1
string join : $PATH
"#;
    let powershell_program = root.join("handoff.ps1");
    std::fs::write(
        &powershell_program,
        r#"
param($Cli, $Root, $Action, $Form)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
foreach ($name in 'IsWindows', 'IsLinux', 'IsMacOS') {
    if (Test-Path "Variable:$name") { Remove-Variable -Name $name -Force }
}
# Unix PowerShell prepends its own installation directory when it starts.
$hostPrefix = "$PSHOME" + [IO.Path]::PathSeparator
if ($env:PATH.StartsWith($hostPrefix, [StringComparison]::Ordinal)) {
    $env:PATH = $env:PATH.Substring($hostPrefix.Length)
}
if ($Form -eq 'child-remove-middle') {
    $entries = $env:PATH.Split(':')
    if (@($entries -ceq "$Root/middle").Count -ne 1) { throw "expected one middle: $env:PATH" }
    $env:PATH = ($entries -cne "$Root/middle") -join ':'
}
if ($Action -eq 'deactivate') {
    & $Cli deactivate powershell | Out-String | Invoke-Expression
} else {
    if ($Form -eq 'child-remove-middle') { Set-Location -LiteralPath "$Root/B" }
    & $Cli --offline activate powershell | Out-String | Invoke-Expression
    Set-Location -LiteralPath "$Root/B"
    Invoke-OsdkHook
}
if ((Get-Command go).Source -cne "$Root/data/shims/go") { throw "shim missing from PATH: $env:PATH" }
if ($Form -eq 'child-remove-middle') {
    & /bin/sh -ec 'cd "$1"; go version' test "$Root/A"
    if ($LASTEXITCODE -ne 0) { throw 'Go shim failed' }
}
if (Test-Path Env:OSDK_ZSH_PATH_MOVED) { throw 'stale PATH record' }
[Console]::WriteLine($env:PATH)
"#,
    )
    .unwrap();
    let zsh_child = r#"
set -e
cli=$1 root=$2 action=$3 form=$4
shim="$OSDK_DATA_DIR/shims"
test "$(command -v go)" = "$shim/go"
if [ "$form" = remove-middle ]; then
    path=( "${(@)path:#$root/middle}" )
fi
case "$action" in
    env)
        cd "$root/B"
        "$cli" --offline env --format json
        exit
        ;;
    deactivate)
        eval "$("$cli" deactivate zsh)"
        ;;
    refresh)
        eval "$("$cli" --offline activate zsh)"
        cd "$root/B"
        _osdk_hook
        _osdk_hook
        ;;
esac
test "$(command -v go)" = "$shim/go" || {
    printf 'Go shim disappeared from PATH <%s>\n' "$PATH" >&2
    exit 1
}
test -z "${OSDK_ZSH_PATH_PENDING+x}${OSDK_ZSH_PATH_MOVED+x}"
printf '%s' "$PATH"
"#;
    let program = r#"
set -e
cli=$OSDK_HANDOFF_CLI root=$1 form=$2
shift 2
shim="$OSDK_DATA_DIR/shims"
if [ "$form" = scalar ]; then
    typeset -U PATH
    path=("$root/left" "$shim" "$root/right" "$shim" "$root/left")
elif [ "$form" = remove-middle ]; then
    typeset -U PATH
    path=("$root/left" "$shim" "$root/middle" "$root/right" "$root/middle")
elif [ "$form" = child-remove-middle ]; then
    typeset -U PATH
    path=("$root/left" "$shim" "$root/middle" "$root/right" "$shim" "$root/middle" "$root/right")
else
    typeset -U PATH path
    PATH="$root/left:$shim:$root/right"
    if [ "$form" = segment ]; then
        PATH="$root/left:$shim:$OSDK_INSTALL_DIR/go/1.22.5/bin:$root/right"
    fi
fi
original=$PATH
eval "$("$cli" --offline activate zsh)"
test "$(command -v go)" = "$shim/go"
test -n "$OSDK_ZSH_PATH_MOVED"
if [ "$1" = native ]; then
    ( cd ../B; "$cli" --offline env --format json ) > "$root/direct.json"
    "$cli" --offline exec --no-deps -- /bin/sh -c '
        test -z "${OSDK_ZSH_PATH_MOVED+x}" || exit 7
        cd ../B
        "$OSDK_HANDOFF_CLI" --offline env --format json
    ' > "$root/exec.json"
    task=$2
    "$cli" --offline run --no-deps "$task" > "$root/task.json"
elif [ "$1" = exec-zsh ]; then
    shift
    "$cli" --offline exec --no-deps -- "$@" > "$root/zsh.out"
else
    actual=$("$@")
    if [ "$form" = child-remove-middle ]; then
        # The skipped record sits between displaced shims and a collapsed
        # copy of right, which must still be restored in order.
        case "$OSDK_ZSH_PATH_MOVED" in
            *":$shim:"*":$root/middle:"*":$root/right:") ;;
            *) printf 'unexpected displacement record <%s>\n' "$OSDK_ZSH_PATH_MOVED" >&2; exit 1 ;;
        esac
        original=$(printf 'osdk-trial-go-1.22.5\n%s' "$root/left:$shim:$root/right:$shim:$root/right")
        printf '%s\n' "$actual"
    fi
    if [ "$actual" != "$original" ]; then
        printf 'expected PATH <%s>, got <%s>\n' "$original" "$actual" >&2
        exit 1
    fi
fi
"#;

    let run = |form: &str, args: &[&std::ffi::OsStr]| {
        let mut zsh = isolated_command(root, &project, &zsh);
        zsh.args(["-f", "-c", program, "test"])
            .arg(root)
            .arg(form)
            .args(args)
            .env("OSDK_HANDOFF_CLI", osdk())
            .env("OSDK_TRUSTED_CONFIG_PATHS", &project);
        let result = run_with_timeout(zsh, ISOLATED_COMMAND_TIMEOUT);
        assert!(
            result.status.success(),
            "{form} {args:?}: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr),
        );
    };
    let path_json = |name| {
        let raw = std::fs::read(root.join(name)).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        json["PATH"].as_str().unwrap().to_owned()
    };
    for form in ["both", "scalar"] {
        for task in ["nested", "nested-lua"] {
            if task == "nested-lua" && !cfg!(feature = "scripts") {
                continue;
            }
            run(form, &["native".as_ref(), task.as_ref()]);
            let direct = path_json("direct.json");
            let left = root.join("left");
            let shims = root.join("data/shims");
            let right = root.join("right");
            let mut entries = vec![&left, &shims, &right];
            if form == "scalar" {
                entries.extend([&shims, &left]);
            }
            assert_eq!(
                std::ffi::OsStr::new(&direct),
                std::env::join_paths(entries).unwrap()
            );
            assert_eq!(path_json("exec.json"), direct, "exec {form}");
            assert_eq!(path_json("task.json"), direct, "{task} {form}");
        }
    }
    for form in ["both", "scalar", "child-remove-middle"] {
        for action in ["deactivate", "refresh"] {
            if let Some(fish) = activation_test_shell("fish") {
                run(
                    form,
                    &[
                        fish.as_os_str(),
                        "--no-config".as_ref(),
                        "-c".as_ref(),
                        fish_program.as_ref(),
                        osdk().as_os_str(),
                        root.as_os_str(),
                        action.as_ref(),
                        form.as_ref(),
                    ],
                );
            }
            if let Some(pwsh) = activation_test_shell("pwsh") {
                run(
                    form,
                    &[
                        pwsh.as_os_str(),
                        "-NoProfile".as_ref(),
                        "-NonInteractive".as_ref(),
                        "-File".as_ref(),
                        powershell_program.as_os_str(),
                        osdk().as_os_str(),
                        root.as_os_str(),
                        action.as_ref(),
                        form.as_ref(),
                    ],
                );
            }
        }
    }
    let left = root.join("left");
    let shims = root.join("data/shims");
    let right = root.join("right");
    let tool = root.join("installs/go/1.22.5/bin");
    for (form, entries) in [
        ("both", vec![&left, &shims, &right]),
        ("scalar", vec![&left, &shims, &right, &shims, &left]),
        ("segment", vec![&left, &shims, &tool, &right]),
        ("remove-middle", vec![&left, &shims, &right]),
    ] {
        let expected = std::env::join_paths(entries).unwrap();
        for action in ["env", "deactivate", "refresh"] {
            run(
                form,
                &[
                    "exec-zsh".as_ref(),
                    zsh.as_os_str(),
                    "-fc".as_ref(),
                    zsh_child.as_ref(),
                    "test".as_ref(),
                    osdk().as_os_str(),
                    root.as_os_str(),
                    action.as_ref(),
                    form.as_ref(),
                ],
            );
            let actual = if action == "env" {
                path_json("zsh.out")
            } else {
                std::fs::read_to_string(root.join("zsh.out")).unwrap()
            };
            assert_eq!(std::ffi::OsStr::new(&actual), expected, "{form}/{action}");
        }
    }
    eprintln!(
        "verified Zsh -> exec/run and exec -> Zsh; Fish available={}, PowerShell available={}",
        activation_test_shell("fish").is_some(),
        activation_test_shell("pwsh").is_some(),
    );
}

#[cfg(unix)]
#[test]
fn bash_path_removal_preserves_manual_directory_deletions() {
    let Some(bash) = activation_test_shell("bash") else {
        eprintln!("skipping manual PATH edit: Bash not available");
        return;
    };
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let (project, _) = activation_go_projects(root);
    let program = r#"
set -eu
cli=$1 root=$2 action=$3 source=$4 edit=$5
shims="$OSDK_DATA_DIR/shims"
if [[ $source == activate ]]; then
    eval "$("$cli" --offline activate bash)"
fi
test "${PATH#"$shims:$OSDK_INSTALL_DIR/go/1.22.5/bin:"}" != "$PATH"
test "$(command -v go)" = "$shims/go"
edited=":$PATH:"
# Bash 3.2 treats slashes in a quoted substitution pattern as delimiters.
pair=":$root/right:$root/middle:"
edited="${edited%%"$pair"*}:$root/right:${edited#*"$pair"}"
if [[ $edit == remove-shim ]]; then
    pair=":$root/left:$shims:"
    edited="${edited%%"$pair"*}:$root/left:${edited#*"$pair"}"
fi
edited="${edited#:}"
export PATH="${edited%:}"
case "$action" in
    env) cd "$root/B"; "$cli" --offline env --format json; exit ;;
    deactivate) eval "$("$cli" deactivate bash)" ;;
    refresh)
        cd "$root/B"
        if [[ $source == activate ]]; then
            _osdk_hook; _osdk_hook
        else
            eval "$("$cli" --offline hook-env --shell bash)"
        fi ;;
esac
hash -r
if [[ $edit == remove-shim ]]; then
    if command -v go >/dev/null; then
        printf 'Unexpected Go entry: %s\n' "$(command -v go)" >&2
        exit 1
    fi
else
    test "$(command -v go)" = "$shims/go"
fi
printf '%s' "$PATH"
"#;
    for (edit, extra_dirs, source) in [
        ("keep-shim", 0, "activate"),
        ("remove-shim", 165, "activate"),
        ("remove-shim", 165, "exec"),
    ] {
        let shim = root.join("data/shims");
        let mut entries = vec![
            root.join("left"),
            shim.clone(),
            root.join("middle"),
            root.join("right"),
            root.join("middle"),
        ];
        entries.extend(
            (0..extra_dirs)
                .map(|index| PathBuf::from(format!("/long-dir-{index:03}-{}", "x".repeat(89)))),
        );
        let initial = std::env::join_paths(&entries).unwrap();
        entries.remove(4);
        if edit == "remove-shim" {
            assert!(initial.len() > 16 * 1024);
            entries.remove(1);
        }
        let expected = std::env::join_paths(&entries).unwrap();
        for action in ["env", "deactivate", "refresh"] {
            let mut command = if source == "exec" {
                let mut command = isolated_command(root, &project, &osdk());
                command
                    .args(["--offline", "exec", "--no-deps", "--"])
                    .arg(&bash);
                command
            } else {
                isolated_command(root, &project, &bash)
            };
            command
                .env("PATH", &initial)
                .args(["--noprofile", "--norc", "-c", program, "test"])
                .arg(osdk())
                .arg(root)
                .args([action, source, edit]);
            let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
            assert!(
                output.status.success(),
                "{source}/{edit}/{action}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            let actual = if action == "env" {
                let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
                json["PATH"].as_str().unwrap().to_owned()
            } else {
                stdout
            };
            assert_eq!(
                std::ffi::OsStr::new(&actual),
                expected,
                "{source}/{edit}/{action}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn exec_starts_with_a_long_path_with_repeated_directories() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let (project, _) = activation_go_projects(root);
    let repeated: Vec<_> = (0..150)
        .map(|index| PathBuf::from(format!("existing-bin-{index:03}-with-path")))
        .collect();
    let left = PathBuf::from("l".repeat(512));
    let right = PathBuf::from("r".repeat(512));
    let shim = root.join("data/shims");
    let path = std::env::join_paths(
        repeated
            .iter()
            .chain([&shim, &left])
            .chain(&repeated)
            .chain([&right]),
    )
    .unwrap();
    let mut command = isolated_command(root, &project, &osdk());
    command.env("PATH", &path).args([
        "--offline",
        "exec",
        "--no-deps",
        "--",
        "/bin/sh",
        "-c",
        r#"test -z "${OSDK_ZSH_PATH_PENDING+x}" && printf '%s' "$PATH""#,
    ]);
    let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
    assert!(
        output.status.success(),
        "PATH length {}: {}",
        path.len(),
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = std::env::join_paths(
        [shim, root.join("installs/go/1.22.5/bin")]
            .into_iter()
            .chain(std::env::split_paths(&path)),
    )
    .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(std::ffi::OsStr::new(&stdout), expected);
}

/// One pinned tool that is not installed (a fresh clone, a `.nvmrc` moved by a
/// pull) used to leave the whole directory unactivated. The hook now activates
/// the rest and names the missing tool -- once, not above every prompt -- while
/// `osdk env` hands out the same environment and names it the same way.
#[test]
fn hook_activates_installed_tools_and_names_a_missing_one_once() {
    let temporary = tempfile::tempdir().unwrap();
    let go = temporary.path().join("installs/go/1.22.5");
    std::fs::create_dir_all(go.join("bin")).unwrap();
    std::fs::write(go.join(".osdk-complete"), b"").unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\ngo = \"1.22\"\nnode = \"99\"\n",
    )
    .unwrap();

    let first = run_isolated_in(temporary.path(), &project, &["hook-env", "--shell", "bash"]);
    let stdout = String::from_utf8_lossy(&first.stdout);
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "{stderr}");
    assert!(stdout.contains("1.22.5"), "go is activated: {stdout}");
    assert!(
        stderr.contains("node@99"),
        "the missing tool is named: {stderr}"
    );
    let marker = stdout
        .lines()
        .find_map(|line| line.strip_prefix("export OSDK_MISSING_WARNED="))
        .expect("the warning is recorded")
        .trim_matches('\'')
        .to_string();

    let again = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["hook-env", "--shell", "bash"],
        &[("OSDK_MISSING_WARNED", &marker)],
    );
    assert!(again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stderr).trim().is_empty(),
        "already warned here: {}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert!(String::from_utf8_lossy(&again.stdout).contains("1.22.5"));

    let env = run_isolated_in(temporary.path(), &project, &["env"]);
    let stderr = String::from_utf8_lossy(&env.stderr);
    assert!(env.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&env.stdout).contains("1.22.5"));
    assert!(stderr.contains("node@99"), "{stderr}");
}

/// Regression: a task failed before running a line because some *other*
/// declared tool -- here an exact conda pin and a static one -- was not
/// installed, while the same command in an activated shell worked. Only the
/// tools a task lists in `tools` are required.
#[test]
fn a_task_runs_past_declared_tools_it_does_not_use() {
    let temporary = tempfile::tempdir().unwrap();
    let go = temporary.path().join("installs/go/1.22.5");
    std::fs::create_dir_all(go.join("bin")).unwrap();
    std::fs::write(go.join(".osdk-complete"), b"").unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let (program, args, env) = print_variable_command("PATH");
    let argv = std::iter::once(program)
        .chain(args)
        .map(|arg| format!("{arg:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[tools]\ngo = \"1.22\"\n\"conda:lz4-c\" = \"1.9.4\"\nnode = \"99\"\n\
             [tasks.show]\nrun = [{{ argv = [{argv}] }}]\n\
             [tasks.needs-node]\ntools = [\"node\"]\nrun = [{{ argv = [{argv}] }}]\n"
        ),
    )
    .unwrap();
    let trusted = project.to_string_lossy().into_owned();
    let mut vars: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    vars.push(("OSDK_TRUSTED_CONFIG_PATHS", &trusted));

    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["--offline", "run", "--no-deps", "show"],
        &vars,
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("1.22.5"),
        "the installed tool is active: {stdout}"
    );
    assert!(stderr.contains("conda:lz4-c@1.9.4"), "{stderr}");
    assert!(stderr.contains("node@99"), "{stderr}");

    // A tool the task does declare is still required: offline, it can be
    // neither found nor installed, and the task does not run.
    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["--offline", "run", "--no-deps", "needs-node"],
        &vars,
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{stdout}");
    assert!(
        !stdout.contains('['),
        "the task must not have run: {stdout}"
    );
}

/// An asdf line listing several versions runs the first installed one.
#[test]
fn where_falls_back_through_an_asdf_version_list() {
    let temporary = tempfile::tempdir().unwrap();
    let install = temporary.path().join("installs/go/1.22.5");
    std::fs::create_dir_all(install.join("bin")).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join(".tool-versions"), "golang 1.99.0 1.22.5\n").unwrap();
    let hook = run_isolated_in(temporary.path(), &project, &["hook-env", "--shell", "bash"]);
    assert!(String::from_utf8_lossy(&hook.stdout).contains("1.22.5"));
    assert!(
        String::from_utf8_lossy(&hook.stderr).trim().is_empty(),
        "nothing is missing: {}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let output = run_isolated_in(temporary.path(), &project, &["where", "go"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .ends_with("1.22.5"));
    let current = run_isolated_in(temporary.path(), &project, &["current", "go"]);
    assert!(
        String::from_utf8_lossy(&current.stdout).contains("go 1.22.5"),
        "{}{}",
        String::from_utf8_lossy(&current.stdout),
        String::from_utf8_lossy(&current.stderr)
    );
}

/// `osdk install` replays the lock, so what runs must be the locked version
/// too -- not the newest install that also matches the declaration. A lock
/// resolved from a different request (the config was edited since) is stale
/// and does not apply.
#[test]
fn where_runs_the_locked_version_of_a_project_declaration() {
    let temporary = tempfile::tempdir().unwrap();
    for version in ["1.22.5", "1.22.9"] {
        let install = temporary.path().join("installs/go").join(version);
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    }
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let key = osdk_core::version::lock_pin::platform_key(osdk_core::platform::Platform::current());
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            "schema = 4\n[platforms.{key}.tools.go]\nrequest = \"1.22\"\nversion = \"1.22.5\"\n"
        ),
    )
    .unwrap();
    let where_go = |declared: &str| {
        std::fs::write(
            project.join("osdk.toml"),
            format!("[tools]\ngo = \"{declared}\"\n"),
        )
        .unwrap();
        let output = run_isolated_in(temporary.path(), &project, &["where", "go"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    };
    assert!(where_go("1.22").ends_with("1.22.5"), "locked version");
    assert!(
        where_go("1").ends_with("1.22.9"),
        "stale lock entry ignored"
    );
}

#[test]
fn where_and_activation_require_the_exact_locked_android_package() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let installs = root.join("installs/android-platforms");
    for version in ["android-36", "android-36.1"] {
        let install = installs.join(version);
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
    }
    let config = project.join("osdk.toml");
    std::fs::write(&config, "[tools]\nandroid-platforms = '=android-36'\n").unwrap();
    let key = platform_key();
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            "schema = 4\n[platforms.{key}.tools.android-platforms]\nrequest = '=android-36'\nversion = 'android-36'\n"
        ),
    )
    .unwrap();
    let query = || run_isolated_in(root, &project, &["where", "android-platforms"]);
    let alias = run_isolated_in(
        root,
        &project,
        &[
            "alias",
            "set",
            "android-platforms",
            "=android-36",
            "=android-36.1",
        ],
    );
    assert!(alias.status.success(), "{alias:?}");
    let installed = query();
    assert!(installed.status.success(), "{installed:?}");
    assert_eq!(
        Path::new(String::from_utf8(installed.stdout).unwrap().trim_end()),
        installs.join("android-36")
    );
    let active = run_isolated_in(root, &project, &["hook-env", "--shell", "bash"]);
    assert!(active.status.success(), "{active:?}");
    let script = String::from_utf8_lossy(&active.stdout);
    assert!(script.contains("android-36"), "{script}");
    assert!(!script.contains("android-36.1"), "{script}");

    let removed = run_isolated_in(
        root,
        &project,
        &["--yes", "uninstall", "android-platforms@android-36"],
    );
    assert!(removed.status.success(), "{removed:?}");
    assert!(!installs.join("android-36").exists());
    assert!(installs.join("android-36.1/.osdk-complete").is_file());
    let missing = query();
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("android-platforms is not installed"),
        "{missing:?}"
    );
    let hook = run_isolated_in(root, &project, &["hook-env", "--shell", "bash"]);
    assert!(hook.status.success(), "{hook:?}");
    assert!(
        String::from_utf8_lossy(&hook.stderr).contains("android-platforms@=android-36"),
        "{hook:?}"
    );

    std::fs::remove_file(project.join("osdk.lock")).unwrap();
    let alias_without_lock = query();
    assert!(
        alias_without_lock.status.success(),
        "{alias_without_lock:?}"
    );
    assert!(String::from_utf8_lossy(&alias_without_lock.stdout)
        .trim_end()
        .ends_with("android-36.1"));
    std::fs::write(&config, "[tools]\nandroid-platforms = 'android-36'\n").unwrap();
    let unpinned = query();
    assert!(unpinned.status.success(), "{unpinned:?}");
    assert_eq!(
        Path::new(String::from_utf8(unpinned.stdout).unwrap().trim_end()),
        installs.join("android-36.1")
    );
}

/// `java = "temurin-21"` must run a Temurin JDK even when a Zulu one with a
/// higher number is installed, and `zulu-21` the Zulu one.
#[test]
fn where_selects_java_within_the_declared_distribution() {
    let temporary = tempfile::tempdir().unwrap();
    for identity in ["21.0.5+11", "zulu-21.0.9+10"] {
        let install = temporary.path().join("installs/java").join(identity);
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    }
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    for (declared, expected) in [("temurin-21", "21.0.5+11"), ("zulu-21", "zulu-21.0.9+10")] {
        std::fs::write(
            project.join("osdk.toml"),
            format!("[tools]\njava = \"{declared}\"\n"),
        )
        .unwrap();
        let output = run_isolated_in(temporary.path(), &project, &["where", "java"]);
        assert!(
            output.status.success(),
            "{declared}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string();
        assert!(Path::new(&path).ends_with(expected), "{declared} -> {path}");
    }
}

#[test]
fn where_finds_a_java_install_through_a_distribution_prefix() {
    let temporary = tempfile::tempdir().unwrap();
    let install = temporary.path().join("installs/java/21.0.5+11");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]
java = \"temurin-21\"
",
    )
    .unwrap();

    for args in [
        &["where", "java"][..],
        &["where", "java@temurin-21.0.5"][..],
    ] {
        let output = run_isolated_in(temporary.path(), &project, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .ends_with("21.0.5+11"));
    }
}

#[test]
fn where_reads_the_selector_after_an_inline_option_containing_at() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(
        temp.path(),
        &["where", "github:acme/tool[asset-regex='asset@linux']@1.2.3"],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("github:acme/tool@1.2.3 is not installed"),
        "{stderr}"
    );
}

#[test]
fn hook_and_where_select_the_requested_python_implementation() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\npython = 'pypy-3.11'\n").unwrap();
    for version in ["3.11.15", "pypy-3.11.15"] {
        let install = temp.path().join("installs/python").join(version);
        std::fs::create_dir_all(install.join("bin")).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    }

    for args in [
        &["hook-env", "--shell", "bash"][..],
        &["where", "python"],
        &["where", "python@pypy-3.11"],
    ] {
        let output = run_isolated_in(temp.path(), &project, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("pypy-3.11.15"), "{args:?}: {stdout}");
    }
}

#[test]
fn alias_rejects_version_shaped_names_and_unknown_unsets() {
    let temporary = tempfile::tempdir().unwrap();
    let shadow = run_isolated(temporary.path(), &["alias", "set", "node", "20", "22"]);
    assert!(!shadow.status.success());
    assert!(String::from_utf8_lossy(&shadow.stderr).contains("looks like a version"));
    let set = run_isolated(temporary.path(), &["alias", "set", "node", "work", "20"]);
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    let missing = run_isolated(temporary.path(), &["alias", "unset", "node", "nosuch"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stdout).is_empty());
    let removed = run_isolated(temporary.path(), &["alias", "unset", "node", "work"]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
}

#[test]
fn exec_exits_with_the_childs_own_code_and_adds_no_error() {
    // Scripts branch on `$?` after `osdk exec -- <cmd>`: the code must be the
    // child's (as with `mise exec` / `npx`), not a generic 1 plus an error line.
    let temporary = tempfile::tempdir().unwrap();
    let (program, arguments, host) = {
        let (program, _, host) = print_variable_command("X");
        #[cfg(windows)]
        let arguments = vec!["/D".to_string(), "/C".into(), "exit 7".into()];
        #[cfg(not(windows))]
        let arguments = vec!["-c".to_string(), "exit 7".into()];
        (program, arguments, host)
    };
    let mut args = vec!["exec", "--no-deps", "--", program.as_str()];
    args.extend(arguments.iter().map(String::as_str));
    let env: Vec<(&str, &str)> = host.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let output = run_isolated_in_with_env(temporary.path(), temporary.path(), &args, &env);
    assert_eq!(output.status.code(), Some(7));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("exited with"), "{stderr}");
}

#[cfg(unix)]
struct ExecProcessGroup(std::process::Child);

#[cfg(unix)]
impl Drop for ExecProcessGroup {
    fn drop(&mut self) {
        // Clean up the fixture even if an assertion fails and a child survives
        // the osdk process. Each invocation has its own process group.
        unsafe { libc::killpg(self.0.id() as libc::pid_t, libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
fn assert_exec_cancelled_by(signal: libc::c_int) {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    for tool in [None, Some("node@20.0.0"), Some("node")] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let mut command = isolated_command(root, root, &osdk());
        command.args(["--offline", "exec", "--no-deps"]);
        let program = match tool {
            None => root.join("probe"),
            Some("node") => {
                let bin = root.join("system/bin");
                command.env("PATH", &bin);
                std::fs::create_dir(root.join("config")).unwrap();
                std::fs::write(
                    root.join("config/config.toml"),
                    "[settings.precedence]\ntool_order = ['system']\n",
                )
                .unwrap();
                bin.join("node")
            }
            Some(_) => {
                let install = root.join("installs/node/20.0.0");
                std::fs::create_dir_all(&install).unwrap();
                std::fs::write(install.join(".osdk-complete"), "").unwrap();
                install.join("bin/node")
            }
        };
        // Bash (including macOS /bin/sh) can discard a PID-only SIGINT while
        // waiting for an external sleep that was not interrupted. Have the
        // target become cat so its reply proves it is ready to receive signals.
        write_executable(
            &program,
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then printf 'v20.0.0\\n'; exit; fi\n\
             exec > \"$1\"\n\
             printf '%s\\n' \"$$\"\n\
             exec /bin/cat\n",
        );
        if let Some(tool) = tool {
            command.args(["--tool", tool]);
        }
        let executable = if tool.is_some() {
            Path::new("node")
        } else {
            &program
        };
        let replies = root.join("replies.log");
        std::fs::File::create(&replies).unwrap();
        // A background test runner may itself ignore SIGINT. Set the
        // foreground caller's disposition before osdk starts: exec preserves
        // ignored signals, and a noninteractive shell cannot reset them.
        unsafe {
            command.pre_exec(move || {
                if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut entry = ExecProcessGroup(
            command
                .arg("--")
                .arg(executable)
                .arg(&replies)
                .stdin(Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let pid = entry.0.id();
        let mut input = entry.0.stdin.take().unwrap();
        input.write_all(b"ready\n").unwrap();
        let deadline = Instant::now() + ISOLATED_COMMAND_TIMEOUT;
        let command_pid = loop {
            let contents = std::fs::read_to_string(&replies).unwrap();
            if let Some((pid, _)) = contents
                .split_once('\n')
                .filter(|(_, reply)| *reply == "ready\n")
            {
                break pid.parse::<u32>().unwrap();
            }
            assert_eq!(
                entry.0.try_wait().unwrap(),
                None,
                "{tool:?} PID {pid} exited before replying: {contents:?}"
            );
            assert!(
                Instant::now() < deadline,
                "{tool:?} PID {pid} did not reply: {contents:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        };

        // Signal just the entry PID, as a CI runner might do.
        assert_eq!(
            unsafe { libc::kill(pid as libc::pid_t, signal) },
            0,
            "signal {signal} to PID {pid}: {}",
            std::io::Error::last_os_error()
        );
        let deadline = Instant::now() + ISOLATED_COMMAND_TIMEOUT;
        let status = loop {
            if let Some(status) = entry.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "{tool:?}: entry PID {pid}, command PID {command_pid} did not exit after signal {signal}"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.signal(), Some(signal), "{tool:?}: {status}");
        let write = input.write_all(b"after exit\n");
        assert!(
            matches!(&write, Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe),
            "{tool:?}: write to command after entry PID {pid} exited: {write:?}"
        );
        assert_eq!(
            command_pid, pid,
            "{tool:?}: command did not take over the entry PID"
        );
    }
}

#[cfg(unix)]
#[test]
fn exec_cancels_on_sigterm() {
    assert_exec_cancelled_by(libc::SIGTERM);
}

#[cfg(unix)]
#[test]
fn exec_cancels_on_sigint() {
    assert_exec_cancelled_by(libc::SIGINT);
}

#[cfg(unix)]
#[test]
fn exec_preserves_the_commands_terminating_signal() {
    use std::os::unix::process::ExitStatusExt;

    let temporary = tempfile::tempdir().unwrap();
    let output = run_isolated(
        temporary.path(),
        &[
            "--offline",
            "exec",
            "--no-deps",
            "--",
            "/bin/sh",
            "-c",
            "kill -TERM \"$$\"",
        ],
    );
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGTERM),
        "{:?}",
        output.status
    );
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn exec_without_a_tool_runs_in_the_activated_environment() {
    let temporary = tempfile::tempdir().unwrap();
    let enabled = run_isolated(temporary.path(), &["model", "env", "enable", "huggingface"]);
    assert!(
        enabled.status.success(),
        "{}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    let endpoint = hook_env_exports(temporary.path())["HF_ENDPOINT"].clone();

    let run = |name: &str, extra: &[(&str, &str)]| {
        let (program, arguments, host) = print_variable_command(name);
        let mut args = vec!["exec", "--no-deps", "--", program.as_str()];
        args.extend(arguments.iter().map(String::as_str));
        let mut env: Vec<(&str, &str)> = host.iter().map(|(k, v)| (*k, v.as_str())).collect();
        env.extend_from_slice(extra);
        let output = run_isolated_in_with_env(temporary.path(), temporary.path(), &args, &env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    assert!(run("HF_ENDPOINT", &[]).contains(&format!("[{endpoint}]")));
    // A variable an earlier activation set and this directory does not goes
    // back to what that activation captured, as its own hook would restore it:
    // removed when it had captured nothing, the user's value when it had.
    let managed = [
        ("STALE_MANAGED", "from-elsewhere"),
        ("OSDK_MANAGED_ENV", "STALE_MANAGED"),
    ];
    let removed = run("STALE_MANAGED", &managed);
    assert!(!removed.contains("from-elsewhere"), "{removed}");
    let mut restoring = managed.to_vec();
    restoring.extend([
        ("OSDK_ORIG_STALE_MANAGED", "users-own"),
        ("OSDK_ORIG_STALE_MANAGED_PRESENT", "1"),
        ("OSDK_ORIG_STALE_MANAGED_SET", "1"),
    ]);
    let restored = run("STALE_MANAGED", &restoring);
    assert!(restored.contains("[users-own]"), "{restored}");
}

#[test]
fn global_model_env_enable_force_and_disable_round_trip() {
    let temporary = tempfile::tempdir().unwrap();
    let enabled = run_isolated(temporary.path(), &["model", "env", "enable", "huggingface"]);
    assert!(
        enabled.status.success(),
        "{}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    let config = std::fs::read_to_string(temporary.path().join("config/config.toml")).unwrap();
    assert!(config.contains("[sources.huggingface]"));
    assert!(config.contains("env = true"));

    let hook = run_isolated(temporary.path(), &["hook-env", "--shell", "bash"]);
    let hook = String::from_utf8(hook.stdout).unwrap();
    assert!(hook.contains("export HF_ENDPOINT='https://huggingface.co'"));
    assert!(hook.contains("export HF_HOME="));
    assert!(hook.contains("export HF_HUB_CACHE="));

    let repeated = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["hook-env", "--shell", "bash"],
        &[
            ("HF_ENDPOINT", "https://huggingface.co"),
            ("OSDK_MANAGED_ENV", "HF_ENDPOINT"),
            ("OSDK_ORIG_HF_ENDPOINT", "https://user.example"),
            ("OSDK_ORIG_HF_ENDPOINT_PRESENT", "1"),
            ("OSDK_ORIG_HF_ENDPOINT_SET", "1"),
        ],
    );
    let repeated = String::from_utf8(repeated.stdout).unwrap();
    assert!(repeated.contains("export HF_ENDPOINT='https://huggingface.co'"));
    assert!(!repeated.contains("export HF_ENDPOINT=\"$OSDK_ORIG_HF_ENDPOINT\""));

    let preserved = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["hook-env", "--shell", "bash"],
        &[("HF_ENDPOINT", "https://user.example")],
    );
    let preserved = String::from_utf8(preserved.stdout).unwrap();
    assert!(!preserved.contains("export HF_ENDPOINT='https://huggingface.co'"));

    let forced = run_isolated(
        temporary.path(),
        &["model", "env", "enable", "huggingface", "--force"],
    );
    assert!(forced.status.success());
    let overridden = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["hook-env", "--shell", "bash"],
        &[("HF_ENDPOINT", "https://user.example")],
    );
    assert!(String::from_utf8(overridden.stdout)
        .unwrap()
        .contains("export HF_ENDPOINT='https://huggingface.co'"));

    let disabled = run_isolated(
        temporary.path(),
        &["model", "env", "disable", "huggingface"],
    );
    assert!(disabled.status.success());
    let restore = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["hook-env", "--shell", "bash"],
        &[
            ("HF_ENDPOINT", "https://huggingface.co"),
            ("OSDK_MANAGED_ENV", "HF_ENDPOINT"),
            ("OSDK_ORIG_HF_ENDPOINT", "https://user.example"),
            ("OSDK_ORIG_HF_ENDPOINT_PRESENT", "1"),
            ("OSDK_ORIG_HF_ENDPOINT_SET", "1"),
        ],
    );
    let restore = String::from_utf8(restore.stdout).unwrap();
    assert!(restore.contains("export HF_ENDPOINT=\"$OSDK_ORIG_HF_ENDPOINT\""));
}

#[test]
fn model_env_rejects_civitai_without_writing_config() {
    let temporary = tempfile::tempdir().unwrap();
    let output = run_isolated(temporary.path(), &["model", "env", "enable", "civitai"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no native environment adapter"));
    assert!(!temporary.path().join("config/config.toml").exists());
}

#[test]
fn global_custom_model_endpoint_suppresses_tokens_by_default() {
    let temporary = tempfile::tempdir().unwrap();
    let added = run_isolated(
        temporary.path(),
        &[
            "source",
            "add",
            "huggingface",
            "--id",
            "corp",
            "--download-url",
            "https://hub.example.test",
        ],
    );
    assert!(added.status.success());
    assert!(
        run_isolated(temporary.path(), &["source", "pin", "huggingface", "corp"])
            .status
            .success()
    );
    assert!(
        run_isolated(temporary.path(), &["model", "env", "enable", "huggingface"])
            .status
            .success()
    );
    let hook = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["hook-env", "--shell", "bash"],
        &[("HF_TOKEN", "secret")],
    );
    let hook = String::from_utf8(hook.stdout).unwrap();
    assert!(hook.contains("export HF_ENDPOINT='https://hub.example.test'"));
    assert!(hook.contains("export HF_TOKEN=''"));
    assert!(hook.contains("export HF_HUB_DISABLE_IMPLICIT_TOKEN='1'"));
    let config = std::fs::read_to_string(temporary.path().join("config/config.toml")).unwrap();
    assert!(!config.contains("secret"));
}

#[test]
fn activation_scripts_refresh_environment_immediately() {
    let temporary = tempfile::tempdir().unwrap();
    for shell in ["bash", "zsh", "fish"] {
        let output = run_isolated(temporary.path(), &["activate", shell]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let script = String::from_utf8(output.stdout).unwrap();
        assert!(script.lines().any(|line| line == "_osdk_hook"));
    }
    let powershell = run_isolated(temporary.path(), &["activate", "powershell"]);
    assert!(String::from_utf8(powershell.stdout)
        .unwrap()
        .contains("Invoke-OsdkHook"));
}

#[test]
fn package_cache_hook_refreshes_managed_values_and_preserves_user_overrides() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"npm@11.5.2"}"#,
    )
    .unwrap();
    let install = temporary.path().join("installs/npm/11.5.2");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    // Build every component separately so the expected string uses the
    // target platform's separator. `Path::join("cache/pkg/npm")` keeps the
    // embedded forward slashes on Windows, while the CLI constructs this path
    // one component at a time and prints backslashes.
    let expected = temporary.path().join("cache").join("pkg").join("npm");

    let initial = run_isolated_in(temporary.path(), &project, &["hook-env", "--shell", "bash"]);
    let initial = String::from_utf8(initial.stdout).unwrap();
    assert!(initial.contains(&format!("export npm_config_cache='{}'", expected.display())));

    let preserved = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["hook-env", "--shell", "bash"],
        &[("npm_config_cache", "/custom/npm")],
    );
    assert!(!String::from_utf8(preserved.stdout)
        .unwrap()
        .contains("export npm_config_cache="));

    let managed = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["hook-env", "--shell", "bash"],
        &[
            ("npm_config_cache", "/old/osdk/pkg/npm"),
            ("OSDK_ORIG_npm_config_cache_SET", "1"),
        ],
    );
    assert!(String::from_utf8(managed.stdout)
        .unwrap()
        .contains(&format!("export npm_config_cache='{}'", expected.display())));
}

#[test]
fn model_use_writes_a_project_declaration_without_downloading() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "# keep this comment\n[settings]\nyes = true\n",
    )
    .unwrap();
    let output = run_isolated(
        temporary.path(),
        &[
            "model",
            "use",
            "fixture",
            "hf:owner/repo@main",
            "--include",
            "*.safetensors",
            "--exclude",
            "original/*",
            "--variant",
            "fp16",
            "--kind",
            "lora",
            "--family",
            "sdxl",
            "--derived-from",
            "hf:stabilityai/stable-diffusion-xl-base-1.0@main",
            "--view",
            "comfyui",
            "--map",
            "weights/=loras",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = std::fs::read_to_string(temporary.path().join("osdk.toml")).unwrap();
    assert!(config.contains("# keep this comment"), "{config}");
    assert!(config.contains("[models.fixture]"), "{config}");
    assert!(
        config.contains("source = \"hf:owner/repo@main\""),
        "{config}"
    );
    assert!(config.contains("include = [\"*.safetensors\"]"), "{config}");
    assert!(config.contains("exclude = [\"original/*\"]"), "{config}");
    assert!(config.contains("variant = \"fp16\""), "{config}");
    assert!(config.contains("kind = \"lora\""), "{config}");
    assert!(config.contains("family = \"sdxl\""), "{config}");
    assert!(
        config.contains("derived_from = \"hf:stabilityai/stable-diffusion-xl-base-1.0@main\""),
        "{config}"
    );
    assert!(
        config.contains("[models.fixture.views.comfyui]"),
        "{config}"
    );
    assert!(config.contains("\"weights/\" = \"loras\""), "{config}");
    assert!(!temporary.path().join("osdk.lock").exists());
}

#[test]
fn model_import_materializes_local_lora_without_project_or_lock_state() {
    let temporary = tempfile::tempdir().unwrap();
    let input = temporary.path().join("style.safetensors");
    std::fs::write(&input, b"local lora bytes").unwrap();
    let input = input.to_str().unwrap();
    let output = run_isolated(
        temporary.path(),
        &[
            "model",
            "import",
            "style",
            input,
            "--kind",
            "lora",
            "--family",
            "sdxl",
            "--derived-from",
            "hf:org/base@main",
            "--view",
            "comfyui",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["model"]["provider"], "local");
    assert_eq!(document["model"]["kind"], "lora");
    assert_eq!(document["model"]["family"], "sdxl");
    assert_eq!(document["model"]["derived_from"], "hf:org/base@main");
    assert_eq!(
        document["model"]["files"][0]["path"],
        "loras/style.safetensors"
    );
    assert!(document["model"]["revision"]
        .as_str()
        .unwrap()
        .starts_with("local-"));
    assert!(!temporary.path().join("osdk.toml").exists());
    assert!(!temporary.path().join("osdk.lock").exists());
    let view = temporary
        .path()
        .join("data/views/comfyui/default/loras/style.safetensors");
    assert_eq!(std::fs::read(&view).unwrap(), b"local lora bytes");

    std::fs::write(input, b"updated local lora").unwrap();
    let updated = run_isolated(
        temporary.path(),
        &[
            "model", "import", "style", input, "--kind", "lora", "--json",
        ],
    );
    assert!(updated.status.success());
    let updated_document: serde_json::Value = serde_json::from_slice(&updated.stdout).unwrap();
    assert_ne!(
        document["model"]["revision"],
        updated_document["model"]["revision"]
    );
    assert_eq!(std::fs::read(&view).unwrap(), b"updated local lora");

    let verify = run_isolated(temporary.path(), &["model", "verify", "style", "--json"]);
    assert!(verify.status.success());
    let verified: serde_json::Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["model"]["provider"], "local");
}

#[test]
fn model_import_rejects_target_path_for_a_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let input = temporary.path().join("bundle");
    std::fs::create_dir_all(&input).unwrap();
    std::fs::write(input.join("model.safetensors"), b"weights").unwrap();
    let output = run_isolated(
        temporary.path(),
        &[
            "model",
            "import",
            "bundle",
            input.to_str().unwrap(),
            "--target-path",
            "loras/model.safetensors",
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("--target-path is supported only when importing one file"));
    assert!(!temporary.path().join("osdk.toml").exists());
    assert!(!temporary.path().join("osdk.lock").exists());
}
#[test]
fn model_import_rejects_conflicting_project_state_and_non_reproducible_views() {
    let temporary = tempfile::tempdir().unwrap();
    let input = temporary.path().join("style.safetensors");
    std::fs::write(&input, b"weights").unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.style]\nsource = \"hf:owner/repo@main\"\n",
    )
    .unwrap();
    let conflict = run_isolated(
        temporary.path(),
        &["model", "import", "style", input.to_str().unwrap()],
    );
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("declared by the project"));
    assert!(!temporary
        .path()
        .join("data/models/style/current.json")
        .exists());

    std::fs::remove_file(temporary.path().join("osdk.toml")).unwrap();
    let hf_cache = run_isolated(
        temporary.path(),
        &[
            "model",
            "import",
            "style",
            input.to_str().unwrap(),
            "--view",
            "hf-cache",
        ],
    );
    assert!(!hf_cache.status.success());
    assert!(String::from_utf8_lossy(&hf_cache.stderr)
        .contains("cannot claim a Hugging Face cache identity"));
    assert!(!temporary
        .path()
        .join("data/models/style/current.json")
        .exists());
}

/// A restore script reads the exit code, so a view that lost a member must not
/// count as rebuilt.
#[test]
fn rebuilding_a_view_names_the_models_it_could_not_restore() {
    // Both names also appear in the error path. Only the model field counts.
    let temporary = tempfile::Builder::new()
        .prefix("baseline-addon-")
        .tempdir()
        .unwrap();
    let root = temporary.path();
    for name in ["base", "addon"] {
        let input = root.join(format!("{name}.safetensors"));
        std::fs::write(&input, name).unwrap();
        let imported = run_isolated(
            root,
            &[
                "model",
                "import",
                name,
                input.to_str().unwrap(),
                "--kind",
                "lora",
                "--view",
                "comfyui",
            ],
        );
        assert!(
            imported.status.success(),
            "{}",
            String::from_utf8_lossy(&imported.stderr)
        );
    }
    let view = root.join("data/views/comfyui/default/loras");
    let rebuild = || {
        std::fs::remove_dir_all(&view).unwrap();
        run_isolated(root, &["model", "view", "rebuild", "comfyui"])
    };
    assert!(rebuild().status.success());
    assert!(view.join("base.safetensors").is_file());
    assert!(view.join("addon.safetensors").is_file());

    std::fs::remove_file(root.join("data/models/addon/current.json")).unwrap();
    let partial = rebuild();
    assert!(!partial.status.success());
    let reasons = String::from_utf8_lossy(&partial.stderr);
    let missing: Vec<_> = reasons
        .lines()
        .filter_map(|line| line.strip_prefix("[comfyui/default] "))
        .map(|entry| entry.split_once(": ").expect("model and reason").0)
        .collect();
    assert_eq!(missing, ["addon"], "{reasons}");
    assert!(view.join("base.safetensors").is_file());
}

#[test]
fn model_view_add_rejects_hf_cache_for_an_imported_local_model_without_state() {
    let temporary = tempfile::tempdir().unwrap();
    let input = temporary.path().join("style.safetensors");
    std::fs::write(&input, b"weights").unwrap();
    let imported = run_isolated(
        temporary.path(),
        &["model", "import", "style", input.to_str().unwrap()],
    );
    assert!(imported.status.success());
    let rejected = run_isolated(
        temporary.path(),
        &["model", "view", "add", "hf-cache", "style"],
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr)
        .contains("cannot claim a Hugging Face cache identity"));
    assert!(!temporary
        .path()
        .join("data/views/.osdk-views.json")
        .exists());
}
#[test]
fn model_import_rejects_cross_platform_unsafe_target_paths_and_local_locks() {
    let temporary = tempfile::tempdir().unwrap();
    let input = temporary.path().join("style.safetensors");
    std::fs::write(&input, b"weights").unwrap();
    let unsafe_target = run_isolated(
        temporary.path(),
        &[
            "model",
            "import",
            "style",
            input.to_str().unwrap(),
            "--target-path",
            "..\\outside.safetensors",
        ],
    );
    assert!(!unsafe_target.status.success());
    assert!(
        String::from_utf8_lossy(&unsafe_target.stderr).contains("unsafe local model target path")
    );
    assert!(!temporary
        .path()
        .join("data/models/style/current.json")
        .exists());

    std::fs::write(
        temporary.path().join("osdk.lock"),
        "schema = 4\n\n[models.style]\nprovider = \"local\"\nrepository = \"style\"\nrequested_revision = \"local-deadbeef\"\nrevision = \"local-deadbeef\"\nendpoint = \"local\"\nfiles = []\n",
    )
    .unwrap();
    let locked = run_isolated(
        temporary.path(),
        &["model", "sync", "style", "--dry-run", "--jsonl"],
    );
    assert!(!locked.status.success());
    assert!(locked.stdout.is_empty());
    assert!(String::from_utf8_lossy(&locked.stderr).contains("non-reproducible local lock entry"));
}
#[test]
fn model_sync_name_limits_dry_run_to_one_declaration() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.first]\nsource = \"hf:owner/first@main\"\n\n[models.second]\nsource = \"hf:owner/second@main\"\n",
    )
    .unwrap();
    let output = run_isolated(temporary.path(), &["model", "sync", "first", "--dry-run"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("would pull first"), "{stdout}");
    assert!(!stdout.contains("second"), "{stdout}");
}

#[test]
fn model_unuse_removes_only_the_named_project_and_lock_entries() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[settings]\nyes = true # keep this comment\n\n[models.first]\nsource = \"hf:owner/first@main\"\n\n[models.second]\nsource = \"hf:owner/second@main\"\n",
    )
    .unwrap();
    std::fs::write(
        temporary.path().join("osdk.lock"),
        "schema = 4\n\n[models.first]\nprovider = \"huggingface\"\nrepository = \"owner/first\"\nrequested_revision = \"main\"\nrevision = \"first-sha\"\nendpoint = \"https://huggingface.co\"\nfiles = []\n\n[models.second]\nprovider = \"huggingface\"\nrepository = \"owner/second\"\nrequested_revision = \"main\"\nrevision = \"second-sha\"\nendpoint = \"https://huggingface.co\"\nfiles = []\n",
    )
    .unwrap();
    let output = run_isolated(
        temporary.path(),
        &["model", "unuse", "first", "--keep-snapshot"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = std::fs::read_to_string(temporary.path().join("osdk.toml")).unwrap();
    assert!(
        config.contains("yes = true # keep this comment"),
        "{config}"
    );
    assert!(!config.contains("[models.first]"), "{config}");
    assert!(config.contains("[models.second]"), "{config}");
    let lock = std::fs::read_to_string(temporary.path().join("osdk.lock")).unwrap();
    assert!(!lock.contains("[models.first]"), "{lock}");
    assert!(lock.contains("[models.second]"), "{lock}");
}

fn publish_model_fixture(root: &Path, name: &str, file: &str) -> osdk_core::model::InstalledModel {
    publish_model_fixture_with_bytes(root, name, file, format!("{name}/{file}").as_bytes())
}

fn publish_model_fixture_with_bytes(
    root: &Path,
    name: &str,
    file: &str,
    bytes: &[u8],
) -> osdk_core::model::InstalledModel {
    use osdk_core::model::{DownloadedModelFile, ModelStore, ProviderId, SnapshotIdentity};
    use osdk_core::pipeline::verify::{hash_file, HashAlgo};

    let mut dirs = osdk_core::dirs::Dirs::resolve_from(|key| {
        (key == "OSDK_DATA_DIR").then(|| root.join("data").display().to_string())
    })
    .unwrap();
    dirs.store = root.join("store");
    let cas = std::sync::Arc::new(osdk_core::store::Cas::new(dirs.store.clone()));
    let store = ModelStore::new(dirs, cas, osdk_core::store::link::LinkMode::Copy);
    let source = root.join(file);
    std::fs::write(&source, bytes).unwrap();
    store
        .publish(
            SnapshotIdentity {
                name: name.into(),
                provider: ProviderId::HuggingFace,
                repository: format!("fixtures/{name}"),
                requested_revision: "main".into(),
                revision: "fixture-revision".into(),
                endpoint: "https://huggingface.co".into(),
                variant: None,
                kind: None,
                family: None,
                derived_from: None,
            },
            vec![DownloadedModelFile {
                path: format!("loras/{file}"),
                source: source.clone(),
                size: bytes.len() as u64,
                sha256: Some(hash_file(&source, HashAlgo::Sha256).unwrap()),
                etag: None,
            }],
        )
        .unwrap()
}

fn write_model_fixture_lock(project: &Path, models: &[&osdk_core::model::InstalledModel]) {
    let mut text = String::from("schema = 4\n");
    for model in models {
        let m = &model.manifest;
        let file = &m.files[0];
        text.push_str(&format!(
            "\n[models.{name}]\nprovider = \"huggingface\"\nrepository = \"{repo}\"\n\
             requested_revision = \"main\"\nrevision = \"{revision}\"\nendpoint = \"{endpoint}\"\n\
             [[models.{name}.files]]\npath = \"{path}\"\nsize = {size}\nsha256 = \"{sha256}\"\n",
            name = m.name,
            repo = m.repository,
            revision = m.revision,
            endpoint = m.endpoint,
            path = file.path,
            size = file.size,
            sha256 = file.sha256.as_deref().unwrap(),
        ));
    }
    std::fs::write(project.join("osdk.lock"), text).unwrap();
}

fn model_fixture_command(root: &Path, project: &Path, args: &[&str]) -> Output {
    let output = run_isolated_in(root, project, args);
    assert!(output.status.success(), "osdk {args:?}: {output:?}");
    output
}

#[test]
fn model_sync_prune_keeps_a_shared_snapshot_from_before_reference_tracking() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let a = root.join("项目 A");
    let b = root.join("项目 B");
    for project in [&a, &b] {
        std::fs::create_dir(project).unwrap();
        std::fs::write(project.join("osdk.toml"), "[tools]\n").unwrap();
    }
    let legacy = publish_model_fixture(root, "legacy", "legacy.safetensors");
    let manifest_path = legacy.path.join(".osdk-model.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    // A snapshot written by the old CLI predates publication provenance.
    manifest.as_object_mut().unwrap().remove("prune_eligible");
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    write_model_fixture_lock(&a, &[&legacy]);
    write_model_fixture_lock(&b, &[&legacy]);
    let b_lock = std::fs::read(b.join("osdk.lock")).unwrap();
    model_fixture_command(root, &a, &["--offline", "model", "sync"]);

    write_model_fixture_lock(&a, &[]);
    let preview = model_fixture_command(
        root,
        &a,
        &[
            "--offline",
            "model",
            "sync",
            "--prune",
            "--dry-run",
            "--jsonl",
        ],
    );
    let events = String::from_utf8(preview.stdout).unwrap();
    for line in events.lines() {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(
            event["status"] != "planned" || event["action"] != "remove",
            "{events}"
        );
    }
    model_fixture_command(root, &a, &["--offline", "model", "sync", "--prune"]);
    model_fixture_command(root, &b, &["model", "path", "legacy"]);
    model_fixture_command(root, &b, &["model", "verify", "legacy"]);
    assert_eq!(std::fs::read(b.join("osdk.lock")).unwrap(), b_lock);
    assert_eq!(
        std::fs::read(legacy.path.join("loras/legacy.safetensors")).unwrap(),
        b"legacy/legacy.safetensors"
    );
    let cas = osdk_core::store::Cas::new(root.join("store"));
    assert!(cas
        .object_path(&legacy.manifest.files[0].cas_hash)
        .is_file());
}

#[test]
fn model_sync_prune_checks_a_registered_projects_current_lock() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let a = root.join("项目 A");
    let b = root.join("项目 B");
    for project in [&a, &b] {
        std::fs::create_dir(project).unwrap();
        std::fs::write(project.join("osdk.toml"), "[tools]\n").unwrap();
    }
    let retired =
        publish_model_fixture_with_bytes(root, "shared", "shared.safetensors", b"retired");
    write_model_fixture_lock(&a, &[&retired]);
    let sync = ["--offline", "model", "sync"];
    model_fixture_command(root, &a, &sync);
    let shared = publish_model_fixture_with_bytes(root, "shared", "shared.safetensors", b"current");
    write_model_fixture_lock(&a, &[&shared]);
    model_fixture_command(root, &a, &sync);
    let other = publish_model_fixture(root, "other", "other.safetensors");
    write_model_fixture_lock(&b, &[&other]);
    model_fixture_command(root, &b, &sync);
    // B switches lock contents and uses the already materialized shared
    // snapshot without running sync again.
    write_model_fixture_lock(&b, &[&shared]);
    let b_lock = std::fs::read(b.join("osdk.lock")).unwrap();
    write_model_fixture_lock(&a, &[]);
    let b_root = dunce::canonicalize(&b).unwrap();
    for (args, removal_status) in [
        (
            &[
                "--offline",
                "model",
                "sync",
                "--prune",
                "--dry-run",
                "--jsonl",
            ][..],
            "planned",
        ),
        (
            &["--offline", "model", "sync", "--prune", "--jsonl"][..],
            "completed",
        ),
    ] {
        let output = model_fixture_command(root, &a, args);
        let events: Vec<serde_json::Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let removed: Vec<_> = events
            .iter()
            .filter(|event| event["status"] == removal_status && event["action"] == "remove")
            .map(|event| event["snapshot"].as_str().unwrap())
            .collect();
        assert_eq!(removed, [retired.snapshot_key()], "{events:?}");
        assert!(events.iter().any(|event| {
            event["snapshot"] == shared.snapshot_key()
                && event["status"] == "skipped"
                && event["project"] == b_root.display().to_string()
        }));
        assert_eq!(retired.path.exists(), removal_status == "planned");
    }
    model_fixture_command(root, &b, &["model", "path", "shared"]);
    model_fixture_command(root, &b, &["model", "verify", "shared"]);
    assert_eq!(std::fs::read(b.join("osdk.lock")).unwrap(), b_lock);
    assert_eq!(
        std::fs::read(shared.path.join("loras/shared.safetensors")).unwrap(),
        b"current"
    );
    let cas = osdk_core::store::Cas::new(root.join("store"));
    assert!(cas
        .object_path(&shared.manifest.files[0].cas_hash)
        .is_file());
    assert!(!cas
        .object_path(&retired.manifest.files[0].cas_hash)
        .exists());
}

#[test]
fn model_unuse_preserves_shared_references_and_remove_reports_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let a = root.join("项目 A");
    let b = root.join("项目 B");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    std::fs::write(a.join("osdk.toml"), "[tools]\n").unwrap();
    model_fixture_command(root, &b, &["project", "add"]);
    let b_root = dunce::canonicalize(&b).unwrap();
    let b_binding = osdk_core::project::binding_dir_for_root(&root.join("config"), &b_root);
    let b_lock = b_binding.join("osdk.lock");
    let old = publish_model_fixture(root, "shared", "old.safetensors");
    write_model_fixture_lock(&a, &[&old]);
    model_fixture_command(root, &a, &["--offline", "model", "sync"]);
    let shared = publish_model_fixture(root, "shared", "shared.safetensors");
    write_model_fixture_lock(&a, &[&shared]);
    write_model_fixture_lock(&b_binding, &[&shared]);
    let lock_bytes = std::fs::read(&b_lock).unwrap();
    for project in [&a, &b] {
        model_fixture_command(root, project, &["--offline", "model", "sync"]);
    }
    model_fixture_command(root, &b, &["model", "view", "add", "comfyui", "shared"]);
    let view = root.join("data/views/comfyui/default/loras/shared.safetensors");
    let unuse = model_fixture_command(root, &a, &["model", "unuse", "shared"]);
    assert!(String::from_utf8_lossy(&unuse.stdout).contains(&b_root.display().to_string()));
    assert!(!old.path.exists());
    assert!(shared.path.is_dir());
    assert_eq!(std::fs::read(&view).unwrap(), b"shared/shared.safetensors");
    assert_eq!(std::fs::read(&b_lock).unwrap(), lock_bytes);
    assert!(!std::fs::read_to_string(a.join("osdk.lock"))
        .unwrap()
        .contains("[models.shared]"));
    model_fixture_command(root, &b, &["model", "verify", "shared"]);

    let remove = model_fixture_command(root, &a, &["model", "remove", "shared"]);
    assert!(String::from_utf8_lossy(&remove.stderr).contains(&b_root.display().to_string()));
    assert!(!shared.path.exists());
    assert!(!view.exists());
    assert_eq!(std::fs::read(&b_lock).unwrap(), lock_bytes);
    let b_id = osdk_core::project::root_id(&b_root);
    let b_refs = root.join("data/model-refs").join(format!("{b_id}.json"));
    let refs: serde_json::Value = serde_json::from_slice(&std::fs::read(&b_refs).unwrap()).unwrap();
    assert_eq!(refs["models"]["shared"][0], shared.snapshot_key());

    let kept = publish_model_fixture(root, "kept", "kept.safetensors");
    model_fixture_command(root, &b, &["model", "use", "kept", "hf:fixtures/kept@main"]);
    let b_config = b_binding.join("osdk.toml");
    assert!(std::fs::read_to_string(&b_config)
        .unwrap()
        .contains("[models.kept]"));
    assert!(!b.join("osdk.toml").exists());
    write_model_fixture_lock(&b_binding, &[&kept]);
    write_model_fixture_lock(&a, &[&kept]);
    model_fixture_command(root, &a, &["--offline", "model", "sync"]);
    write_model_fixture_lock(&a, &[]);
    model_fixture_command(root, &a, &["--offline", "model", "sync"]);
    model_fixture_command(root, &b, &["--offline", "model", "sync"]);
    model_fixture_command(root, &b, &["model", "unuse", "kept", "--keep-snapshot"]);
    assert!(!std::fs::read_to_string(&b_lock)
        .unwrap()
        .contains("[models.kept]"));
    assert!(!std::fs::read_to_string(&b_config)
        .unwrap()
        .contains("[models.kept]"));
    model_fixture_command(root, &b, &["--offline", "model", "sync", "--prune"]);
    model_fixture_command(root, &a, &["--offline", "model", "sync", "--prune"]);
    assert!(kept.path.is_dir());
    let refs: serde_json::Value = serde_json::from_slice(&std::fs::read(&b_refs).unwrap()).unwrap();
    assert!(refs["models"].get("kept").is_none());
    assert!(refs["retired"].get("kept").is_none());
}

#[test]
fn model_unuse_keep_snapshot_survives_the_last_project_releasing_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let a = root.join("项目 A");
    let b = root.join("项目 B");
    for project in [&a, &b] {
        std::fs::create_dir(project).unwrap();
        std::fs::write(project.join("osdk.toml"), "[tools]\n").unwrap();
    }
    let unkept = publish_model_fixture(root, "shared", "unkept.safetensors");
    write_model_fixture_lock(&a, &[&unkept]);
    let sync = ["--offline", "model", "sync"];
    model_fixture_command(root, &a, &sync);
    let shared = publish_model_fixture(root, "shared", "shared.safetensors");
    for project in [&a, &b] {
        write_model_fixture_lock(project, &[&shared]);
        model_fixture_command(root, project, &sync);
    }
    model_fixture_command(root, &b, &["model", "unuse", "shared", "--keep-snapshot"]);
    write_model_fixture_lock(&a, &[]);
    let prune = ["--offline", "model", "sync", "--prune", "--jsonl"];
    let preview = model_fixture_command(
        root,
        &a,
        &[
            "--offline",
            "model",
            "sync",
            "--prune",
            "--dry-run",
            "--jsonl",
        ],
    );
    let events = String::from_utf8(preview.stdout).unwrap();
    let planned: Vec<_> = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["status"] == "planned" && event["action"] == "remove")
        .collect();
    assert_eq!(planned.len(), 1, "{events}");
    assert_eq!(planned[0]["snapshot"], unkept.snapshot_key());
    model_fixture_command(root, &a, &prune);
    let cas = osdk_core::store::Cas::new(root.join("store"));
    assert!(!unkept.path.exists());
    assert!(!cas.object_path(&unkept.manifest.files[0].cas_hash).exists());
    assert_eq!(
        std::fs::read(shared.path.join("loras/shared.safetensors")).unwrap(),
        b"shared/shared.safetensors"
    );
    assert!(cas
        .object_path(&shared.manifest.files[0].cas_hash)
        .is_file());
    model_fixture_command(root, &b, &["model", "verify", "shared"]);

    model_fixture_command(root, &a, &["model", "remove", "shared"]);
    assert!(!shared.path.exists());
    let published_again = publish_model_fixture(root, "shared", "shared.safetensors");
    assert_eq!(published_again.snapshot_key(), shared.snapshot_key());
    write_model_fixture_lock(&a, &[&published_again]);
    model_fixture_command(root, &a, &sync);
    write_model_fixture_lock(&a, &[]);
    model_fixture_command(root, &a, &prune);
    assert!(!published_again.path.exists());
}

#[test]
fn model_sync_prune_preserves_other_projects_and_prunes_exact_retired_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let a = root.join("项目 A");
    let b = root.join("项目 B");
    let subdir = a.join("child");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::create_dir(&b).unwrap();
    for project in [&a, &b] {
        std::fs::write(project.join("osdk.toml"), "[tools]\n").unwrap();
    }
    let a_retired = publish_model_fixture(root, "retired", "retired.safetensors");
    let old_selection = publish_model_fixture(root, "select", "old.safetensors");
    let shared = publish_model_fixture(root, "shared", "shared.safetensors");
    let b_only = publish_model_fixture(root, "other", "other.safetensors");
    let b_selection = publish_model_fixture(root, "mixed", "b.safetensors");
    let legacy = publish_model_fixture(root, "legacy", "legacy.safetensors");
    write_model_fixture_lock(&a, &[&a_retired, &old_selection, &shared]);
    write_model_fixture_lock(&b, &[&shared, &b_only, &b_selection]);
    let b_lock = std::fs::read(b.join("osdk.lock")).unwrap();
    let sync = ["--offline", "model", "sync"];
    let preview = [
        "--offline",
        "model",
        "sync",
        "--prune",
        "--dry-run",
        "--jsonl",
    ];
    let prune = ["--offline", "model", "sync", "--prune", "--jsonl"];
    let local_input = root.join("local.safetensors");
    std::fs::write(&local_input, b"machine-local bytes").unwrap();
    let imported = parsed_json(model_fixture_command(
        root,
        &b,
        &[
            "model",
            "import",
            "local-style",
            local_input.to_str().unwrap(),
            "--json",
        ],
    ));
    let local = PathBuf::from(imported["model"]["snapshot_path"].as_str().unwrap());
    let first = model_fixture_command(root, &subdir, &preview);
    assert!(
        !String::from_utf8_lossy(&first.stdout).contains("\"action\":\"remove\""),
        "{first:?}"
    );

    std::thread::scope(|scope| {
        scope.spawn(|| model_fixture_command(root, &subdir, &sync));
        scope.spawn(|| model_fixture_command(root, &b, &sync));
    });
    model_fixture_command(root, &b, &["model", "view", "add", "comfyui", "other"]);
    let view_file = root.join("data/views/comfyui/default/loras/other.safetensors");
    let a_selection = publish_model_fixture(root, "mixed", "a.safetensors");
    write_model_fixture_lock(&a, &[&a_selection]);
    model_fixture_command(root, &subdir, &["--offline", "model", "sync", "mixed"]);
    let new_selection = publish_model_fixture(root, "select", "new.safetensors");
    assert_eq!(
        old_selection.manifest.revision,
        new_selection.manifest.revision
    );
    assert_ne!(old_selection.path, new_selection.path);
    write_model_fixture_lock(&a, &[&new_selection]);
    model_fixture_command(root, &subdir, &["--offline", "model", "sync", "select"]);
    let a_lock = a.join("osdk.lock");
    let mut lock_text = std::fs::read_to_string(&a_lock).unwrap();
    lock_text.push_str("\n[models.select.views.comfyui]\nprofile = \"new-view\"\n");
    std::fs::write(&a_lock, lock_text).unwrap();
    let a_root = dunce::canonicalize(&a).unwrap();
    let a_id = osdk_core::project::root_id(&a_root);
    let a_refs = root.join("data/model-refs").join(format!("{a_id}.json"));
    let view_state = root.join("data/views/.osdk-views.json");
    let current = root.join("data/models/select/current.json");
    let stable = root.join("data/models/select/current");
    let stable_target = dunce::canonicalize(&stable).unwrap();
    let tracked = [a_lock, a_refs, view_state, current, view_file.clone()]
        .map(|path| (std::fs::read(&path).unwrap(), path));
    let new_view = root.join("data/views/comfyui/new-view/loras/new.safetensors");
    let parse = |output: Output| -> Vec<serde_json::Value> {
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let removed = |events: &[serde_json::Value], status| -> Vec<PathBuf> {
        events
            .iter()
            .filter(|event| event["action"] == "remove" && event["status"] == status)
            .map(|event| PathBuf::from(event["path"].as_str().unwrap()))
            .collect()
    };
    let planned = parse(model_fixture_command(root, &subdir, &preview));
    assert!(planned.iter().all(|event| event["dry_run"] == true));
    for (bytes, path) in tracked {
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{}", path.display());
    }
    assert_eq!(dunce::canonicalize(&stable).unwrap(), stable_target);
    assert!(!new_view.exists());
    let removal = planned
        .iter()
        .find(|event| event["status"] == "planned")
        .unwrap();
    assert_eq!(removal["project"], a_root.display().to_string());
    assert_eq!(removal["snapshot"], a_retired.snapshot_key());
    assert_eq!(
        removed(&planned, "planned"),
        [a_retired.path.clone(), old_selection.path.clone()]
    );
    assert!(a_retired.path.is_dir() && old_selection.path.is_dir());
    let b_id = osdk_core::project::root_id(&dunce::canonicalize(&b).unwrap());
    let b_refs = root.join("data/model-refs").join(format!("{b_id}.json"));
    let b_registration = std::fs::read(&b_refs).unwrap();
    std::fs::write(&b_refs, b"unfinished reference").unwrap();
    let corrupt = run_isolated_in(root, &a, &prune);
    assert!(!corrupt.status.success());
    assert!(String::from_utf8_lossy(&corrupt.stderr).contains("invalid model references"));
    assert!(a_retired.path.is_dir() && old_selection.path.is_dir());
    std::fs::write(&b_refs, &b_registration).unwrap();

    let executed = parse(model_fixture_command(root, &a, &prune));
    assert_eq!(
        removed(&executed, "completed"),
        removed(&planned, "planned")
    );
    let skipped = executed
        .iter()
        .find(|event| event["model"] == "shared")
        .unwrap();
    assert_eq!(skipped["status"], "skipped");
    assert_eq!(
        skipped["project"],
        dunce::canonicalize(&b).unwrap().display().to_string()
    );
    assert_eq!(skipped["snapshot"], shared.snapshot_key());
    assert!(skipped["reason"].as_str().unwrap().contains("项目 B"));
    for events in [&planned, &executed] {
        let summary = events.last().unwrap();
        assert_eq!(summary["event"], "summary");
        assert_eq!(summary["removed"], 2);
        assert_eq!(summary["skipped"], 2);
    }
    assert_eq!(std::fs::read(new_view).unwrap(), b"select/new.safetensors");
    let cas = osdk_core::store::Cas::new(root.join("store"));
    for model in [&a_retired, &old_selection] {
        assert!(!model.path.exists());
        assert!(!cas.object_path(&model.manifest.files[0].cas_hash).exists());
    }
    for model in [
        &b_only,
        &shared,
        &legacy,
        &new_selection,
        &a_selection,
        &b_selection,
    ] {
        let file = &model.manifest.files[0];
        assert!(cas.object_path(&file.cas_hash).is_file());
        assert_eq!(
            osdk_core::store::hash_file(&model.path.join(&file.path)).unwrap(),
            file.cas_hash,
        );
    }
    assert_eq!(std::fs::read(b.join("osdk.lock")).unwrap(), b_lock);
    assert_eq!(std::fs::read(b_refs).unwrap(), b_registration);
    assert_eq!(
        std::fs::read(local.join("local.safetensors")).unwrap(),
        b"machine-local bytes"
    );
    for name in ["other", "shared", "local-style"] {
        model_fixture_command(root, &b, &["model", "verify", name]);
    }
    assert_eq!(
        std::fs::read(view_file).unwrap(),
        b"other/other.safetensors"
    );
    assert_eq!(
        std::fs::read(root.join("data/models/select/current/loras/new.safetensors")).unwrap(),
        b"select/new.safetensors"
    );
    assert!(removed(&parse(model_fixture_command(root, &a, &prune)), "completed").is_empty());
}
#[test]
fn civitai_implicit_lora_kind_is_stable_and_metadata_changes_relock() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.fixture]\nsource = \"civitai:456@123\"\nfamily = \"sdxl\"\nderived_from = \"hf:org/base@main\"\n",
    )
    .unwrap();
    std::fs::write(
        temporary.path().join("osdk.lock"),
        "schema = 4\n\n[models.fixture]\nprovider = \"civitai\"\nrepository = \"456\"\nrequested_revision = \"123\"\nrevision = \"123\"\nendpoint = \"https://civitai.com\"\nkind = \"lora\"\nfamily = \"sdxl\"\nderived_from = \"hf:org/base@main\"\nfiles = []\n",
    )
    .unwrap();

    let stable = run_isolated(
        temporary.path(),
        &["model", "sync", "fixture", "--dry-run", "--jsonl"],
    );
    assert!(stable.status.success());
    let stable_events: Vec<serde_json::Value> = String::from_utf8(stable.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(stable_events
        .iter()
        .any(|event| event["action"] == "restore"));
    assert!(!stable_events
        .iter()
        .any(|event| event["action"] == "relock"));

    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.fixture]\nsource = \"civitai:456@123\"\nfamily = \"flux\"\nderived_from = \"hf:org/base@main\"\n",
    )
    .unwrap();
    let changed = run_isolated(
        temporary.path(),
        &["model", "sync", "fixture", "--dry-run", "--jsonl"],
    );
    assert!(changed.status.success());
    let changed_events: Vec<serde_json::Value> = String::from_utf8(changed.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(changed_events
        .iter()
        .any(|event| event["action"] == "relock"));
}
#[test]
fn model_sync_dry_run_bootstraps_an_empty_lock_from_declarations() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.fixture]\nsource = \"hf:owner/repo@main\"\ninclude = [\"*.safetensors\"]\n",
    )
    .unwrap();

    let output = run_isolated(temporary.path(), &["model", "sync", "--dry-run"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("would pull fixture (hf:owner/repo@main) from project declaration"),
        "{stdout}"
    );
    assert!(!temporary.path().join("osdk.lock").exists());
}

// The regression this fixes: bootstrapping used to trigger only when the whole
// model lock was empty, so a `[models]` entry added by hand to a project that
// already had a locked model was silently ignored. With a non-empty lock, a
// newly declared model must still be recognized and (dry-run) reported as a
// pull. Dry run keeps this cross-platform -- no fixture server needed.
#[test]
fn model_sync_dry_run_pulls_a_declaration_added_to_a_non_empty_lock() {
    let temporary = tempfile::tempdir().unwrap();
    // A lock that already describes one model (no local snapshot behind it).
    std::fs::write(
        temporary.path().join("osdk.lock"),
        "schema = 2\n\n[models.existing]\nprovider = \"huggingface\"\n\
         repository = \"owner/existing\"\nrequested_revision = \"main\"\n\
         revision = \"abc123\"\nendpoint = \"https://huggingface.co\"\nfiles = []\n",
    )
    .unwrap();
    // Config declares the existing model plus a brand-new one.
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.existing]\nsource = \"hf:owner/existing@main\"\n\n\
         [models.added]\nsource = \"hf:owner/added@main\"\n",
    )
    .unwrap();

    let output = run_isolated(temporary.path(), &["model", "sync", "--dry-run"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    // The newly declared model is picked up despite the lock being non-empty.
    assert!(
        stdout.contains("would pull added (hf:owner/added@main) from project declaration"),
        "{stdout}"
    );
    // The already-locked, unchanged declaration is not reported as a config
    // bootstrap; it belongs to the replay pass instead.
    assert!(
        !stdout.contains("existing (hf:owner/existing@main) from project declaration"),
        "{stdout}"
    );
}

// A declaration whose identity changed against the lock (edited `source`) must
// be reported as a re-lock, not treated as up to date.
#[test]
fn model_sync_dry_run_relocks_a_changed_declaration() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.lock"),
        "schema = 2\n\n[models.fixture]\nprovider = \"huggingface\"\n\
         repository = \"owner/repo\"\nrequested_revision = \"main\"\n\
         revision = \"abc123\"\nendpoint = \"https://huggingface.co\"\nfiles = []\n",
    )
    .unwrap();
    // Same name, different requested revision than the lock records.
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.fixture]\nsource = \"hf:owner/repo@dev\"\n",
    )
    .unwrap();

    let output = run_isolated(temporary.path(), &["model", "sync", "--dry-run"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("would re-lock fixture (hf:owner/repo@dev) from declaration changed"),
        "{stdout}"
    );
}

// Several declared models are all collected for the (concurrent) download pass, not
// just the first. Dry run keeps this cross-platform; concurrency itself is
// bounded by `sources.model_jobs` and exercised by the synchronization path's own tests.
#[test]
fn model_sync_dry_run_reports_every_declared_model() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.first]\nsource = \"hf:owner/first@main\"\n\n\
         [models.second]\nsource = \"hf:owner/second@main\"\n\n\
         [models.third]\nsource = \"ms:owner/third@master\"\n",
    )
    .unwrap();

    let output = run_isolated(temporary.path(), &["model", "sync", "--dry-run"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("would pull first (hf:owner/first@main) from project declaration"),
        "{stdout}"
    );
    assert!(
        stdout.contains("would pull second (hf:owner/second@main) from project declaration"),
        "{stdout}"
    );
    assert!(
        stdout.contains("would pull third (ms:owner/third@master) from project declaration"),
        "{stdout}"
    );
}

// Windows runners can block a child process from connecting back to a listener
// owned by the test process. The same provider/pull contract runs in-process in
// osdk-core on Windows; keep this cross-process CLI topology on Unix.
#[cfg(not(windows))]
#[test]
fn huggingface_model_sync_materializes_and_locks_snapshot() {
    let payload = br#"{"model":"fixture"}"#.to_vec();
    let digest =
        osdk_core::pipeline::verify::hash_bytes(&payload, osdk_core::pipeline::HashAlgo::Sha256);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server_payload = payload.clone();
    let server = std::thread::spawn(move || {
        for request_number in 0..2 {
            let mut stream =
                accept_fixture_connection(&listener, "Hugging Face pull fixture server");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            if request_number == 0 {
                let body = format!(
                    r#"{{"sha":"abc123","siblings":[{{"rfilename":"config.json","lfs":{{"sha256":"{digest}","size":{}}}}}]}}"#,
                    server_payload.len()
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n",
                    server_payload.len()
                )
                .unwrap();
                stream.write_all(&server_payload).unwrap();
            }
        }
    });

    let temporary = tempfile::tempdir().unwrap();
    let endpoint = format!("http://{address}");
    std::fs::write(
        temporary.path().join("osdk.toml"),
        format!(
            "[models.fixture]\nsource = \"hf:owner/repo@main\"\nendpoint = \"{endpoint}\"\ninclude = [\"config.json\"]\nvariant = \"declared\"\n"
        ),
    )
    .unwrap();
    let trusted = temporary.path().to_string_lossy().into_owned();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["model", "sync", "fixture"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    let path = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["model", "path", "fixture"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        path.status.success(),
        "{}",
        String::from_utf8_lossy(&path.stderr)
    );
    let snapshot = PathBuf::from(String::from_utf8(path.stdout).unwrap().trim());
    assert_eq!(
        std::fs::read(snapshot.join("config.json")).unwrap(),
        payload
    );
    let lock = std::fs::read_to_string(temporary.path().join("osdk.lock")).unwrap();
    assert!(lock.contains("[models.fixture]"));
    assert!(lock.contains("revision = \"abc123\""));
    assert!(lock.contains("variant = \"declared\""));
    assert!(lock.contains("sha256 ="));
}

// Restoring a locked snapshot must go back to the custom endpoint the lock
// recorded. The declaration loses its `endpoint` before the restore, so the
// lock is the only place the private host is named; a restore that ranks the
// public sources instead never reaches this server and the join times out.
#[cfg(not(windows))]
#[test]
fn model_sync_restores_from_the_custom_endpoint_recorded_in_the_lock() {
    let payload = br#"{"model":"fixture"}"#.to_vec();
    let digest =
        osdk_core::pipeline::verify::hash_bytes(&payload, osdk_core::pipeline::HashAlgo::Sha256);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server_payload = payload.clone();
    let server = std::thread::spawn(move || {
        // Metadata and one file for the pull, then metadata again for the
        // restore. `model remove` drops the snapshot but leaves the bytes in the
        // CAS, so the restore re-resolves the revision here and links the file
        // from the store: that third request is what proves which host it used.
        let mut paths = Vec::new();
        for _ in 0..3 {
            let mut stream = accept_fixture_connection(&listener, "model restore fixture");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
            if path.starts_with("/api/") {
                let body = format!(
                    r#"{{"sha":"abc123","siblings":[{{"rfilename":"config.json","lfs":{{"sha256":"{digest}","size":{}}}}}]}}"#,
                    server_payload.len()
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n",
                    server_payload.len()
                )
                .unwrap();
                stream.write_all(&server_payload).unwrap();
            }
            paths.push(path);
        }
        paths
    });

    let temporary = tempfile::tempdir().unwrap();
    let endpoint = format!("http://{address}");
    let declaration =
        "[models.fixture]\nsource = \"hf:owner/repo@main\"\ninclude = [\"config.json\"]\n";
    std::fs::write(
        temporary.path().join("osdk.toml"),
        format!("{declaration}endpoint = \"{endpoint}\"\n"),
    )
    .unwrap();
    let trusted = temporary.path().to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let output = run_isolated_in_with_env(
            temporary.path(),
            temporary.path(),
            args,
            &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
        );
        assert!(
            output.status.success(),
            "osdk {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };
    run(&["model", "sync", "fixture"]);
    let lock = std::fs::read_to_string(temporary.path().join("osdk.lock")).unwrap();
    assert!(
        lock.contains(&format!("endpoint = \"{endpoint}\"")),
        "{lock}"
    );

    run(&["model", "remove", "fixture"]);
    std::fs::write(temporary.path().join("osdk.toml"), declaration).unwrap();
    let restored = run(&["model", "sync", "fixture"]);
    assert!(
        String::from_utf8_lossy(&restored.stdout).contains("restored fixture"),
        "{}",
        String::from_utf8_lossy(&restored.stdout)
    );
    let paths = server.join().unwrap();
    assert_eq!(
        paths
            .iter()
            .filter(|path| path.starts_with("/api/"))
            .count(),
        2,
        "{paths:?}"
    );

    let path = run(&["model", "path", "fixture"]);
    let snapshot = PathBuf::from(String::from_utf8(path.stdout).unwrap().trim());
    assert_eq!(
        std::fs::read(snapshot.join("config.json")).unwrap(),
        payload
    );
}

// End-to-end declarative flow (Unix, needs the fixture server): a project with
// a `[models.<name>.views]` declaration pulls, and the pull both records the
// views in the lock and renders the consumer view without a separate
// `model view add`. This is the config -> lock -> view chain, asserted by
// reading the produced files (not exit codes).
#[cfg(not(windows))]
#[test]
fn declared_model_sync_records_views_in_lock_and_renders_view() {
    let payload = br#"{"model":"fixture"}"#.to_vec();
    let digest =
        osdk_core::pipeline::verify::hash_bytes(&payload, osdk_core::pipeline::HashAlgo::Sha256);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server_payload = payload.clone();
    let server = std::thread::spawn(move || {
        for request_number in 0..2 {
            let mut stream = accept_fixture_connection(&listener, "HF declared-views fixture");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            if request_number == 0 {
                let body = format!(
                    r#"{{"sha":"abc123","siblings":[{{"rfilename":"config.json","lfs":{{"sha256":"{digest}","size":{}}}}}]}}"#,
                    server_payload.len()
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n",
                    server_payload.len()
                )
                .unwrap();
                stream.write_all(&server_payload).unwrap();
            }
        }
    });

    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let endpoint = format!("http://{address}");
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[models.fixture]\nsource = \"hf:owner/repo@main\"\nendpoint = \"{endpoint}\"\n\
             [models.fixture.views.comfyui]\n\
             map = {{ \"config.json\" = \"configs\" }}\n"
        ),
    )
    .unwrap();
    let trusted = project.to_string_lossy().into_owned();
    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["model", "sync"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();

    // 1) The lock carries the declared view.
    let lock = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lock.contains("[models.fixture.views.comfyui]"), "{lock}");
    assert!(lock.contains("profile = \"default\""), "{lock}");
    assert!(lock.contains("\"config.json\" = \"configs\""), "{lock}");

    // 2) The view was rendered: read the actual placed file through the view.
    let view_list = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["model", "view", "path", "comfyui"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        view_list.status.success(),
        "{}",
        String::from_utf8_lossy(&view_list.stderr)
    );
    let view_root = PathBuf::from(String::from_utf8(view_list.stdout).unwrap().trim());
    let placed = view_root.join("configs").join("config.json");
    assert!(
        placed.is_file(),
        "view file missing at {}",
        placed.display()
    );
    assert_eq!(std::fs::read(&placed).unwrap(), payload);

    // 3) The state file records the membership (so `view list` shows it).
    let state =
        std::fs::read_to_string(temporary.path().join("data/views/.osdk-views.json")).unwrap();
    assert!(state.contains("fixture"), "{state}");
}

// See `huggingface_model_sync_materializes_and_locks_snapshot`.
#[cfg(not(windows))]
#[test]
fn modelscope_model_use_sync_materializes_and_locks_manifest_revision() {
    let payload = br#"{"model":"modelscope-fixture"}"#.to_vec();
    let digest =
        osdk_core::pipeline::verify::hash_bytes(&payload, osdk_core::pipeline::HashAlgo::Sha256);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server_payload = payload.clone();
    let server = std::thread::spawn(move || {
        for request_number in 0..2 {
            let mut stream = accept_fixture_connection(&listener, "ModelScope pull fixture server");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            if request_number == 0 {
                let body = format!(
                    r#"{{"Code":200,"Success":true,"Message":"success","Data":{{"Files":[{{"Path":"config.json","Size":{},"Sha256":"{digest}","Type":"blob"}}]}}}}"#,
                    server_payload.len()
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_payload.len()
                )
                .unwrap();
                stream.write_all(&server_payload).unwrap();
            }
        }
    });

    let temporary = tempfile::tempdir().unwrap();
    let endpoint = format!("http://{address}");
    let output = run_isolated(
        temporary.path(),
        &[
            "model",
            "use",
            "fixture",
            "ms:owner/repo@master",
            "--endpoint",
            &endpoint,
            "--sync",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    let path = run_isolated(temporary.path(), &["model", "path", "fixture"]);
    let snapshot = PathBuf::from(String::from_utf8(path.stdout).unwrap().trim());
    assert_eq!(
        std::fs::read(snapshot.join("config.json")).unwrap(),
        payload
    );
    let lock = std::fs::read_to_string(temporary.path().join("osdk.lock")).unwrap();
    assert!(lock.contains("provider = \"modelscope\""));
    assert!(lock.contains("revision = \"master+manifest-"));
}

// See `huggingface_model_sync_materializes_and_locks_snapshot`.
#[cfg(not(windows))]
#[test]
fn model_source_test_probes_target_file_and_prints_ranking() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for request_number in 0..2 {
            let mut stream =
                accept_fixture_connection(&listener, "model source probe fixture server");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(!request
                .to_ascii_lowercase()
                .contains("authorization: bearer"));
            if request_number == 0 {
                assert!(request.contains("/api/models/owner/repo/revision/main"));
                let body = r#"{"sha":"abc123","siblings":[{"rfilename":"weights.bin","size":4}]}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                assert!(request
                    .to_ascii_lowercase()
                    .contains("range: bytes=0-65535"));
                stream
                    .write_all(
                        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/4\r\nConnection: close\r\n\r\ndata",
                    )
                    .unwrap();
            }
        }
    });
    let temporary = tempfile::tempdir().unwrap();
    let endpoint = format!("http://{address}");
    let added = run_isolated(
        temporary.path(),
        &[
            "source",
            "add",
            "huggingface",
            "--id",
            "fixture",
            "--download-url",
            &endpoint,
        ],
    );
    assert!(added.status.success());
    std::fs::write(
        temporary.path().join("config/config.toml"),
        format!(
            r#"
[sources.huggingface]
disable = ["official"]

[[sources.huggingface.custom]]
id = "fixture"
kind = "custom"
download_url = "{endpoint}"
"#
        ),
    )
    .unwrap();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "source",
            "test",
            "huggingface",
            "--model",
            "owner/repo@main",
        ],
        &[("HF_TOKEN", "must-not-leak")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("fixture"));
}

// See `huggingface_model_sync_materializes_and_locks_snapshot`.
#[cfg(not(windows))]
#[test]
fn model_use_sync_fails_over_within_provider() {
    let failing = TcpListener::bind("127.0.0.1:0").unwrap();
    let failing_address = failing.local_addr().unwrap();
    let failing_server = std::thread::spawn(move || {
        let mut stream =
            accept_fixture_connection(&failing, "failing model endpoint fixture server");
        let mut request = [0u8; 2048];
        let _ = stream.read(&mut request);
        stream
            .write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
    });

    let payload = br#"{"model":"fallback"}"#.to_vec();
    let digest =
        osdk_core::pipeline::verify::hash_bytes(&payload, osdk_core::pipeline::HashAlgo::Sha256);
    let healthy = TcpListener::bind("127.0.0.1:0").unwrap();
    let healthy_address = healthy.local_addr().unwrap();
    let server_payload = payload.clone();
    let healthy_server = std::thread::spawn(move || {
        for request_number in 0..2 {
            let mut stream =
                accept_fixture_connection(&healthy, "healthy model endpoint fixture server");
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            if request_number == 0 {
                let body = format!(
                    r#"{{"sha":"abc123","siblings":[{{"rfilename":"config.json","lfs":{{"sha256":"{digest}","size":{}}}}}]}}"#,
                    server_payload.len()
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_payload.len()
                )
                .unwrap();
                stream.write_all(&server_payload).unwrap();
            }
        }
    });

    let temporary = tempfile::tempdir().unwrap();
    let config = format!(
        r#"
[sources]
selection = "ordered"

[sources.huggingface]
disable = ["official"]

[[sources.huggingface.custom]]
id = "failing"
kind = "custom"
download_url = "http://{failing_address}"
priority = 0

[[sources.huggingface.custom]]
id = "healthy"
kind = "custom"
download_url = "http://{healthy_address}"
priority = 1
"#
    );
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(temporary.path().join("config/config.toml"), config).unwrap();
    let output = run_isolated(
        temporary.path(),
        &["model", "use", "fixture", "hf:owner/repo@main", "--sync"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    failing_server.join().unwrap();
    healthy_server.join().unwrap();
    let path = run_isolated(temporary.path(), &["model", "path", "fixture"]);
    let snapshot = PathBuf::from(String::from_utf8(path.stdout).unwrap().trim());
    assert_eq!(
        std::fs::read(snapshot.join("config.json")).unwrap(),
        payload
    );
}

#[test]
fn destructive_commands_require_explicit_non_interactive_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("cache/downloads/archive.tar.gz");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&archive, b"fixture").unwrap();

    let output = run_isolated(temp.path(), &["--quiet", "cache", "clean"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("rerun with --yes"));
    assert!(archive.is_file());
}

#[test]
fn yes_flag_confirms_cache_clean() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("cache/downloads/archive.tar.gz");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&archive, b"fixture").unwrap();

    let output = run_isolated(temp.path(), &["--yes", "cache", "clean"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!archive.exists());
    assert!(temp.path().join("cache/downloads").is_dir());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("shared cleanup lock"));
}

#[test]
fn cache_clean_warns_for_pip_and_preserves_other_native_cache_roots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let pip = root.join("cache/pkg/pip");
    std::fs::create_dir_all(&pip).unwrap();
    std::fs::write(pip.join("wheel"), b"cached pip wheel").unwrap();
    let uv = root.join("cache/pkg/uv");
    std::fs::create_dir_all(&uv).unwrap();
    std::fs::write(uv.join("wheel"), b"cached uv wheel").unwrap();
    let protected = [
        "cache/pkg/npm",
        "cache/npm/v1/cache",
        "cache/pkg/pnpm",
        "cache/pkg/pnpm-store",
        "cache/pkg/cargo/bin",
        "data/cargo/bin",
        "data/cargo/config",
        "cache/pkg/go-mod",
        "cache/pkg/go-build",
        "cache/pkg/gradle",
        "cache/pkg/yarn",
        "cache/pkg/yarn-classic",
        "cache/pkg/bun",
        "cache/pkg/deno",
        "cache/pkg/models",
        "cache/remote",
        "cache/sources",
        "data/global/pnpm",
        "data/global/yarn",
        "data/models",
        "data/shims",
        "data/skills",
        "config",
        "store/npm",
        "installs",
    ];
    for directory in protected {
        let path = root.join(directory);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("keep"), directory).unwrap();
    }

    let prune = run_isolated(root, &["cache", "prune"]);
    assert!(prune.status.success(), "{:?}", prune);
    assert!(String::from_utf8_lossy(&prune.stdout).contains("managed uv is unavailable"));
    assert!(pip.join("wheel").is_file());
    assert!(uv.join("wheel").is_file());

    let unconfirmed = run_isolated(root, &["cache", "clean"]);
    assert!(!unconfirmed.status.success());
    let stderr = String::from_utf8_lossy(&unconfirmed.stderr);
    assert!(
        stderr
            .lines()
            .next()
            .unwrap()
            .contains("shared cleanup lock"),
        "{stderr}"
    );
    assert!(stderr.contains("rerun with --yes"), "{stderr}");
    assert!(pip.join("wheel").is_file());

    let output = run_isolated(root, &["--yes", "--lang", "zh", "cache", "clean"]);
    assert!(output.status.success(), "{:?}", output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("没有共享清理锁"));
    assert!(!pip.exists());
    assert!(!uv.join("wheel").exists());
    for directory in protected {
        assert_eq!(
            std::fs::read_to_string(root.join(directory).join("keep")).unwrap(),
            directory
        );
    }
}

#[test]
fn cache_clean_uv_fallback_respects_shared_and_exclusive_root_locks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let uv = root.join("cache/pkg/uv");
    let wheel = uv.join("archive-v0/wheel");
    std::fs::create_dir_all(wheel.parent().unwrap()).unwrap();
    std::fs::write(&wheel, b"cached wheel").unwrap();
    let pip = root.join("cache/pkg/pip");
    std::fs::create_dir_all(&pip).unwrap();
    std::fs::write(pip.join("wheel"), b"pip cache").unwrap();
    let lock_path = uv.join(".lock");
    std::fs::write(&lock_path, b"original lock").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        lock.metadata().unwrap().ino()
    };

    for shared in [true, false] {
        if shared {
            lock.lock_shared().unwrap();
        } else {
            lock.lock().unwrap();
        }
        let output = run_isolated(root, &["--yes", "cache", "clean"]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("is in use"), "{stderr}");
        assert!(
            stderr.contains("download cache cleanup completed"),
            "{stderr}"
        );
        assert!(wheel.is_file());
        assert!(lock_path.is_file());
        assert!(pip.join("wheel").is_file());
        lock.unlock().unwrap();
    }

    let output = run_isolated(root, &["--yes", "cache", "clean"]);
    assert!(output.status.success(), "{:?}", output);
    assert!(!pip.exists());
    assert_eq!(std::fs::read_dir(&uv).unwrap().count(), 1);
    assert_eq!(std::fs::read(&lock_path).unwrap(), b"original lock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&lock_path).unwrap().ino(), inode);
    }
}

#[cfg(unix)]
#[test]
fn cache_clean_uv_fallback_creates_lock_and_removes_links_without_following_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let uv = root.join("cache/pkg/uv");
    let model_dir = root.join("data/models");
    std::fs::create_dir_all(&uv).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();
    let model = model_dir.join("model.gguf");
    std::fs::write(&model, b"model data").unwrap();
    std::os::unix::fs::symlink(&model_dir, uv.join("link")).unwrap();

    let output = run_isolated(root, &["--yes", "cache", "clean"]);
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(std::fs::read(&model).unwrap(), b"model data");
    assert!(uv.join(".lock").is_file());
    assert_eq!(std::fs::read_dir(&uv).unwrap().count(), 1);
}

#[test]
fn cache_env_lists_both_pnpm_store_variable_generations() {
    let temporary = tempfile::tempdir().unwrap();
    let output = run_isolated(temporary.path(), &["cache", "env"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let package_cache = temporary.path().join("cache").join("pkg");
    let store = package_cache.join("pnpm-store");
    assert!(stdout.contains(&format!(
        "PNPM_HOME={}",
        package_cache.join("pnpm").display()
    )));
    assert!(stdout.contains(&format!("npm_config_store_dir={}", store.display())));
    assert!(stdout.contains(&format!("pnpm_config_store_dir={}", store.display())));
}

#[test]
fn store_gc_waits_for_publication_and_rescans_after_acquiring_the_lock() {
    use osdk_core::store::{
        manifest::{FileEntry, Manifest},
        Cas,
    };
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cas = Cas::new(root.join("store"));
    let source = root.join("weights.bin");
    std::fs::write(&source, b"new object").unwrap();
    let (hash, _, _) = cas.ingest_preserve(&source).unwrap();
    let lock = std::fs::File::create_new(cas.root().join(".osdk-gc.lock")).unwrap();

    // Wait for real lock contention, not an arbitrary delay after spawning.
    let wait_for_lock = |args: &[&str]| {
        let mut child = isolated_command(root, root, &osdk())
            .args(["--offline", "--yes", "-vv"])
            .args(args)
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if line.contains("waiting for CAS lock") {
                    let _ = sender.send(());
                }
            }
        });
        if receiver.recv_timeout(ISOLATED_COMMAND_TIMEOUT).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("no contention signal for {args:?}");
        }
        child
    };
    lock.lock_shared().unwrap();
    let mut prune = wait_for_lock(&["prune"]);
    assert!(cas.has_object(&hash));
    let install = root.join("installs/demo/1");
    std::fs::create_dir_all(&install).unwrap();
    let mut manifest = Manifest::new("demo", "1", "copy");
    manifest.files.push(FileEntry {
        path: "weights.bin".into(),
        hash: Some(hash.clone()),
        mode: 0,
        symlink: None,
    });
    manifest.save(&install).unwrap();
    lock.unlock().unwrap();
    assert!(prune.wait().unwrap().success());
    assert!(cas.has_object(&hash));

    // Exercise the real model and skill (ingest_tree) publication paths too.
    let skill = root.join("demo");
    std::fs::create_dir(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: fixture\n---\n",
    )
    .unwrap();
    for args in [
        &["model", "import", "demo", "weights.bin"][..],
        &["skills", "add", "./demo", "-a", "codex", "--no-lock"][..],
    ] {
        lock.lock().unwrap();
        let mut publisher = wait_for_lock(args);
        lock.unlock().unwrap();
        assert!(publisher.wait().unwrap().success(), "{args:?}");
    }
}

#[test]
fn prune_preview_is_read_only_bounded_and_matches_confirmed_cleanup() {
    use osdk_core::store::{link::LinkMode, Cas};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let preview = ["prune", "--dry-run"];
    let empty = run_isolated(root, &preview);
    assert!(empty.status.success(), "{empty:?}");
    assert!(String::from_utf8_lossy(&empty.stdout).contains("0 object(s), 0 logical bytes"));
    for dir in ["store", "installs", "data", "cache", "config"] {
        assert!(!root.join(dir).exists(), "dry-run created {dir}");
    }

    let cas = Cas::new(root.join("store"));
    let source = root.join("payload");
    let mut hashes = Vec::new();
    for index in 0..23 {
        std::fs::write(&source, [index, 1]).unwrap();
        hashes.push(cas.ingest(&source).unwrap().0);
    }
    hashes.sort();
    let unrelated = cas.root().join("private.tmp");
    std::fs::write(&unrelated, b"keep").unwrap();
    let extracted = root.join("extracted");
    std::fs::create_dir(&extracted).unwrap();
    let mut live = Vec::new();
    for (dir, content) in [("installs/demo/1", "tool"), ("data/models/demo", "model")] {
        std::fs::write(extracted.join("file"), content).unwrap();
        let report = cas
            .ingest_tree(&extracted, &root.join(dir), "demo", "1", LinkMode::Copy)
            .unwrap();
        live.push(
            report
                .manifest
                .referenced_hashes()
                .next()
                .unwrap()
                .to_string(),
        );
    }

    let output = run_isolated(root, &preview);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("23 object(s), 46 logical bytes"),
        "{stdout}"
    );
    assert!(stdout.contains("3 more"), "{stdout}");
    assert!(!stdout.contains("private") && !stdout.contains(&root.display().to_string()));
    for (index, hash) in hashes.iter().enumerate() {
        assert_eq!(
            stdout.contains(&format!("{hash}  2 B")),
            index < 20,
            "{stdout}"
        );
        assert!(cas.has_object(hash));
    }
    for hash in &live {
        assert!(!stdout.contains(hash));
    }
    assert!(!run_isolated(root, &["prune"]).status.success());
    assert!(hashes.iter().all(|hash| cas.has_object(hash)));

    // The actual command rescans. An object can acquire a reference since preview.
    std::fs::write(extracted.join("file"), [0, 1]).unwrap();
    let report = cas
        .ingest_tree(
            &extracted,
            &root.join("installs/new/1"),
            "new",
            "1",
            LinkMode::Copy,
        )
        .unwrap();
    live.push(
        report
            .manifest
            .referenced_hashes()
            .next()
            .unwrap()
            .to_string(),
    );
    let output = run_isolated(root, &["--yes", "prune"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("pruned 22 object(s), 44 B"));
    assert!(live.iter().all(|hash| cas.has_object(hash)));
    for hash in &hashes {
        assert_eq!(cas.has_object(hash), live.contains(hash));
    }
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep");
}

#[test]
fn prune_preview_rejects_corrupt_manifests_without_printing_private_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bad = root.join("data/models/private");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join(".osdk-manifest.json"), b"{broken").unwrap();
    for args in [["prune", "--dry-run"], ["--yes", "prune"]] {
        let output = run_isolated(root, &args);
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("corrupt manifest"), "{stderr}");
        assert!(!stderr.contains("private") && !stderr.contains(&root.display().to_string()));
        let output = run_isolated_in_with_env(
            root,
            root,
            &args,
            &[(
                "OSDK_INSTALL_DIR",
                "data/models/private/.osdk-manifest.json",
            )],
        );
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("cannot validate osdk directories"),
            "{stderr}"
        );
        assert!(!stderr.contains("private"), "{stderr}");
    }
}

#[test]
fn prune_keeps_objects_used_by_staged_skills() {
    use osdk_core::skills::install::{read_skill_dir, stage};
    use osdk_core::store::{hash_file, link::LinkMode, Cas};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = osdk_core::dirs::Dirs {
        data: root.join("data"),
        store: root.join("store"),
        installs: root.join("installs"),
        cache: root.join("cache"),
        config: root.join("config"),
    };
    let skill = root.join("skill");
    std::fs::create_dir(&skill).unwrap();
    let file = skill.join("SKILL.md");
    std::fs::write(&file, "---\nname: demo\ndescription: example\n---\n").unwrap();
    // This is skill content, even when it resembles a model snapshot path.
    let docs = skill.join("snapshots/example");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join(".osdk-model.json"), b"example content").unwrap();
    let package = read_skill_dir(&skill).unwrap();
    stage(&dirs, "local:demo", &package, LinkMode::Copy).unwrap();
    let cas = Cas::new(dirs.store);
    let hash = hash_file(&file).unwrap();
    assert!(cas.has_object(&hash));
    let preview = run_isolated(root, &["prune", "--dry-run"]);
    assert!(preview.status.success(), "{preview:?}");
    assert!(String::from_utf8_lossy(&preview.stdout).contains("0 object(s), 0 logical bytes"));
    let output = run_isolated(root, &["--yes", "prune"]);
    assert!(output.status.success(), "{output:?}");
    assert!(cas.has_object(&hash));
}

#[test]
fn yes_environment_confirms_prune() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["prune"],
        &[("OSDK_YES", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("pruned 0 object"));
}

#[test]
fn non_interactive_confirmation_error_is_localized() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["cache", "clean"],
        &[("OSDK_LANG", "zh")],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("非交互模式需要确认"));
}

#[test]
fn safe_project_pins_do_not_require_trust() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\nnode = \"20\"\n[alias.tools.node]\ndefault = \"20\"\n",
    )
    .unwrap();

    let output = run_isolated_in(temp.path(), &project, &["config", "list"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("node = 20"));
}

/// Read-only commands skip the trust *gate*, not the project *config*.
///
/// `bypasses_trust_check` routed `task list` through a loader that reads only
/// user-global configuration, so the command whose entire job is to print what
/// the project declares reported "no tasks defined" for every project -- this
/// repository included, whose `[tasks]` table is the documented answer to "what
/// does CI run". Nothing failed and nothing warned: exit code 0, and output
/// that reads as a legitimate "there are none".
///
/// `osdk run <task>` stays gated and therefore used the full loader, which is
/// how a task could be runnable while being unlistable -- two code paths
/// disagreeing about whether the same table exists.
#[test]
fn read_only_commands_see_the_project_config_they_report_on() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // Deliberately free of trust-requiring keys: this must work with no trust
    // record at all, which is the point of the read-only exemption.
    std::fs::write(
        project.join("osdk.toml"),
        "[tasks]\nlisted-task = \"echo hi\"\n",
    )
    .unwrap();

    let listed = run_isolated_in(temp.path(), &project, &["task", "list"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(
        stdout.contains("listed-task"),
        "`task list` must print the project's task; got: {stdout}"
    );

    // `task info` reads the same set and was empty for the same reason.
    let info = run_isolated_in(temp.path(), &project, &["task", "info", "listed-task"]);
    assert!(
        info.status.success(),
        "{}",
        String::from_utf8_lossy(&info.stderr)
    );
    assert!(
        String::from_utf8_lossy(&info.stdout).contains("echo hi"),
        "`task info` must resolve the project's task"
    );
}

#[test]
fn task_deps_lists_the_order_tasks_run_in() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        r#"[tasks]
format = "echo format"
lint = { run = "echo lint", wait_for = ["format"] }
check = { run = "echo check", depends = ["lint", "format"] }
"#,
    )
    .unwrap();
    let output = run_isolated(temporary.path(), &["task", "deps", "check"]);
    assert!(output.status.success());
    let listed = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        listed.lines().collect::<Vec<_>>(),
        ["1. format", "2. lint", "3. check"]
    );
}

#[test]
fn task_add_preserves_metadata_and_execution_order() {
    let shell_path = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("System32")
    } else {
        PathBuf::from("/usr/bin:/bin")
    };
    let original = r#"[tasks.prepare]
run = "echo prepare"

[tasks.ci]
# Steps run after prepare.
run  =  "echo ci-v1" # main command
depends = ["prepare"]
description = "CI checks"
alias = ["check"]
run_post = "echo cleanup"
"#;
    for (extra, saved_run, expected) in [
        (
            &[][..],
            r#""echo ci-v2""#,
            &["prepare", "ci-v2", "cleanup"][..],
        ),
        (
            &["--run", "echo second"][..],
            r#"["echo ci-v2", "echo second"]"#,
            &["prepare", "ci-v2", "second", "cleanup"][..],
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("osdk.toml");
        std::fs::write(&config, original).unwrap();

        let cli = |args: &[&str]| {
            let output = run_isolated_in_with_env(
                temp.path(),
                temp.path(),
                args,
                &[("PATH", &shell_path.to_string_lossy())],
            );
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        let mut args = vec!["task", "add", "ci", "--run", "echo ci-v2"];
        args.extend_from_slice(extra);
        cli(&args);
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            original.replace(r#""echo ci-v1""#, saved_run)
        );
        let info = cli(&["task", "info", "ci"]);
        let info: toml::Table = toml::from_str(&info).unwrap();
        assert_eq!(info["description"].as_str(), Some("CI checks"));
        assert_eq!(info["run_post"].as_str(), Some("echo cleanup"));
        assert_eq!(
            cli(&["task", "deps", "ci"]).lines().collect::<Vec<_>>(),
            ["1. prepare", "2. ci"]
        );
        for task in ["ci", "check"] {
            assert_eq!(cli(&["run", task]).lines().collect::<Vec<_>>(), expected);
        }
    }
}

#[test]
fn task_add_replaces_explicit_options_in_tables() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("osdk.toml");
    let original = r#"[tasks]
first = "echo first"
second = "echo second"
old = "echo old"
ci = { run="echo before", depends = ["old"], description = "Old", alias = ["check"], when = { os = "macos" }, run_windows = "echo windows" } # platform task

[tasks.regular]
run = "echo before"
# Run these prerequisites.
depends  =  ["old"] # prerequisite list
# List help.
description  =  "Old" # summary
alias = ["other"]
"#;
    std::fs::write(&config, original).unwrap();
    for name in ["ci", "regular"] {
        let output = run_isolated(
            temp.path(),
            &[
                "task",
                "add",
                name,
                "--run",
                "echo after",
                "--desc",
                "New",
                "--depends",
                "first",
                "--depends",
                "second",
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let saved = std::fs::read_to_string(&config).unwrap();
    assert_eq!(
        saved,
        original
            .replace("\"echo before\"", "\"echo after\"")
            .replace("[\"old\"]", "[\"first\", \"second\"]")
            .replace("\"Old\"", "\"New\"")
    );
}

#[test]
fn task_add_uses_shorthand_only_for_new_single_command_tasks() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("osdk.toml");
    std::fs::write(
        &config,
        r#"[tasks]
plain = "echo old" # keep this comment
steps = ["echo old", "echo step"]
with-desc = "echo old"

[tools]
node = "20"

# CI 任务说明
[[tasks.ci]]
cmd = "echo ci-v1"

[[tasks.ci]]
cmd = "echo finish"
"#,
    )
    .unwrap();
    for (name, extra) in [
        ("new", &[][..]),
        ("plain", &[][..]),
        ("steps", &["--run", "echo step"][..]),
        ("with-desc", &["--desc", "help"][..]),
        ("ci", &[][..]),
    ] {
        let mut args = vec!["task", "add", name, "--run", "echo new"];
        args.extend_from_slice(extra);
        let output = run_isolated(temp.path(), &args);
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let saved = std::fs::read_to_string(&config).unwrap();
    let doc: toml::Table = toml::from_str(&saved).unwrap();
    let tasks = &doc["tasks"];
    assert_eq!(tasks["new"].as_str(), Some("echo new"));
    assert_eq!(tasks["plain"]["run"].as_str(), Some("echo new"));
    assert!(saved.contains("} # keep this comment"));
    let steps = tasks["steps"]["run"].as_array().unwrap();
    assert_eq!(
        steps,
        &[
            toml::Value::from("echo new"),
            toml::Value::from("echo step")
        ]
    );
    assert_eq!(tasks["with-desc"]["run"].as_str(), Some("echo new"));
    assert_eq!(tasks["with-desc"]["description"].as_str(), Some("help"));
    // The array-of-tables shorthand is promoted to a task table while keeping
    // its header comment and its position relative to the surrounding tables.
    assert_eq!(tasks["ci"]["run"].as_str(), Some("echo new"));
    assert!(
        saved.contains("# CI 任务说明"),
        "header comment lost: {saved}"
    );
    assert!(
        saved.contains("[tasks.ci]"),
        "not promoted to a table: {saved}"
    );
    assert!(
        !saved.contains("[[tasks.ci]]"),
        "array header kept: {saved}"
    );
    let tools_pos = saved.find("[tools]").expect("tools table kept");
    let ci_pos = saved.find("[tasks.ci]").expect("ci table present");
    assert!(tools_pos < ci_pos, "table order changed: {saved}");

    let shell_path = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("System32")
    } else {
        PathBuf::from("/usr/bin:/bin")
    };
    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["run", "ci"],
        &[("PATH", &shell_path.to_string_lossy())],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), "new");
}

#[test]
fn task_add_rejects_an_inherited_alias_before_writing_the_child() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("child");
    let nested = child.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let parent = temp.path().join("osdk.toml");
    let base = "[tasks.ci]\nrun = \"echo ci\"\nalias = [\"check\"]\n";
    let config = child.join("osdk.toml");
    let original = "extends = \"../osdk.toml\"\n";
    std::fs::write(&parent, base).unwrap();
    std::fs::write(&config, original).unwrap();
    let output = run_isolated_in(
        temp.path(),
        &nested,
        &[
            "task",
            "add",
            "check",
            "--run",
            "echo replacement",
            "--desc",
            "New",
        ],
    );
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("alias `check`") && error.contains("`ci`"),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&parent).unwrap(), base);
    assert!(!nested.join("osdk.toml").exists());
    let alias = run_isolated_in(temp.path(), &nested, &["task", "deps", "check"]);
    assert!(alias.status.success(), "{alias:?}");
    assert_eq!(String::from_utf8_lossy(&alias.stdout).trim_end(), "1. ci");
}

#[test]
fn task_add_rejects_a_conflicting_body_before_saving() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("osdk.toml");
    for (field, value) in [
        ("file", "ci.sh"),
        #[cfg(feature = "scripts")]
        ("lua", "return 0"),
    ] {
        let original = format!("[tasks.ci]\n{field} = \"{value}\"\n");
        std::fs::write(&config, &original).unwrap();
        let output = run_isolated(temp.path(), &["task", "add", "ci", "--run", "echo new"]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("`run` and `{field}`")), "{stderr}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);

        for run in ["", " \t "] {
            let output = run_isolated(temp.path(), &["task", "add", "ci", "--run", run]);
            assert!(!output.status.success(), "accepted {run:?} for {field}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("empty command"), "{stderr}");
            assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        }
    }
}

/// The exemption must not become a silent widening of trust.
///
/// Loading the project config for read-only commands is only safe while the
/// commands that *act* on it stay refused. Without this, the fix above would be
/// indistinguishable from "untrusted configs are now honoured everywhere".
#[test]
fn loading_project_config_for_read_only_commands_does_not_unlock_the_gate() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // `[sources]` requires trust (WeakensVerification); `[tasks]` gives the run
    // path something to attempt.
    std::fs::write(
        project.join("osdk.toml"),
        "[sources]\nselection = \"ordered\"\n[tasks]\nlisted-task = \"echo hi\"\n",
    )
    .unwrap();

    // Read-only still works despite the untrusted, trust-requiring table.
    let listed = run_isolated_in(temp.path(), &project, &["task", "list"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert!(String::from_utf8_lossy(&listed.stdout).contains("listed-task"));

    // ...and the command that would execute it is still refused.
    let refused = run_isolated_in(temp.path(), &project, &["run", "listed-task"]);
    assert!(
        !refused.status.success(),
        "`run` must stay gated on an untrusted config; stdout: {}",
        String::from_utf8_lossy(&refused.stdout)
    );
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("is not trusted"), "{message}");

    // A command that installs is likewise still refused.
    let install = run_isolated_in(temp.path(), &project, &["install"]);
    assert!(
        !install.status.success(),
        "`install` must stay gated on an untrusted config"
    );
    assert!(
        String::from_utf8_lossy(&install.stderr).contains("is not trusted"),
        "`install` must be refused for the trust reason, not some other error"
    );
}

#[test]
fn trust_is_content_bound_and_untrust_blocks_dangerous_project_config() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config = project.join("osdk.toml");
    std::fs::write(
        &config,
        "[tools]\nnode = \"20\"\n[sources]\nselection = \"ordered\"\n",
    )
    .unwrap();

    let rejected = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("is not trusted"));

    let trusted = run_isolated_in(temp.path(), &project, &["--yes", "trust"]);
    assert!(
        trusted.status.success(),
        "{}",
        String::from_utf8_lossy(&trusted.stderr)
    );
    let accepted = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(accepted.status.success());

    // Bumping a tool version is not a governed change: `[tools]` grants no
    // execution on its own, so an existing approval must survive it. This is
    // the papercut the key-level gate exists to remove -- under the old
    // whole-file hash this demanded re-approval.
    std::fs::write(
        &config,
        "[tools]\nnode = \"22\"\n[sources]\nselection = \"ordered\"\n",
    )
    .unwrap();
    let bumped = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(
        bumped.status.success(),
        "bumping a tool version must not invalidate trust: {}",
        String::from_utf8_lossy(&bumped.stderr)
    );

    // Editing the governed `[sources]` table does invalidate it, and the
    // refusal must name the key so the user knows what to review.
    std::fs::write(
        &config,
        "[tools]\nnode = \"22\"\n[sources]\nselection = \"auto\"\n",
    )
    .unwrap();
    let changed = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(!changed.status.success());
    let message = String::from_utf8_lossy(&changed.stderr);
    assert!(message.contains("is not trusted"), "{message}");
    assert!(message.contains("sources"), "{message}");

    let config_value = config.to_string_lossy().into_owned();
    let retrusted = run_isolated_in(temp.path(), &project, &["--yes", "trust", &config_value]);
    assert!(retrusted.status.success());
    let listed = run_isolated_in(temp.path(), &project, &["trust", "list"]);
    assert!(listed.status.success());
    // The label is `active`, not `trusted`: `list` now distinguishes a record
    // that still applies from one whose file changed or went missing.
    assert!(String::from_utf8_lossy(&listed.stdout).contains("active"));

    let removed = run_isolated_in(temp.path(), &project, &["untrust"]);
    assert!(removed.status.success());
    let rejected_again = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(!rejected_again.status.success());
}

/// Model configuration gates no command whatever it contains: models are
/// content, never executed by osdk, and downloads verify against pinned
/// digests. Even an `endpoint`/`insecure` override is not a trust surface.
/// A command with a scope (`deps`) must still pass in a config whose only
/// content is an endpoint-carrying model.
#[test]
fn model_config_never_requires_trust_even_with_an_endpoint() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config = project.join("osdk.toml");

    // Source + include + a view mapping: no gate.
    std::fs::write(
        &config,
        "[models.sd]\nsource = \"hf:runwayml/stable-diffusion-v1-5@main\"\n         include = [\"*.safetensors\"]\n         [models.sd.views.comfyui.map]\nunet = \"diffusion_models\"\n",
    )
    .unwrap();
    let accepted = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(
        accepted.status.success(),
        "a [models] declaration must need no trust: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );

    // Endpoint on the same entry changes nothing.
    std::fs::write(
        &config,
        "[models.sd]\nsource = \"hf:runwayml/stable-diffusion-v1-5@main\"\n         endpoint = \"https://mirror.example.com\"\n",
    )
    .unwrap();
    let still_accepted = run_isolated_in(temp.path(), &project, &["deps"]);
    assert!(
        still_accepted.status.success(),
        "an endpoint override on a model must not require trust: {}",
        String::from_utf8_lossy(&still_accepted.stderr)
    );
}

#[test]
fn trusted_config_path_whitelist_allows_ci_without_persisted_trust() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[settings]\nyes = true\n[tools]\nnode = \"20\"\n",
    )
    .unwrap();

    let project_value = project.to_string_lossy().into_owned();
    let output = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["config", "list"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &project_value)],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn terminal_prompt_accepts_interactive_confirmation() {
    use std::fs::File;
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("cache/downloads/archive.tar.gz");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&archive, b"fixture").unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let mut master_fd = -1;
    let mut slave_fd = -1;
    let result = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(
        result,
        0,
        "openpty failed: {}",
        std::io::Error::last_os_error()
    );
    use std::os::fd::FromRawFd;
    let mut master = unsafe { File::from_raw_fd(master_fd) };
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    let flags = unsafe { libc::fcntl(master_fd, libc::F_GETFL) };
    assert_ne!(
        flags,
        -1,
        "F_GETFL failed: {}",
        std::io::Error::last_os_error()
    );
    assert_ne!(
        unsafe { libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        -1,
        "F_SETFL failed: {}",
        std::io::Error::last_os_error()
    );
    let mut command = Command::new(osdk());
    command
        .args(["cache", "clean"])
        .current_dir(temp.path())
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "")
        .env("LANG", "C")
        .env("OSDK_DATA_DIR", temp.path().join("data"))
        .env("OSDK_CACHE_DIR", temp.path().join("cache"))
        .env("OSDK_CONFIG_DIR", temp.path().join("config"))
        .env("OSDK_STORE_DIR", temp.path().join("store"))
        .env("OSDK_INSTALL_DIR", temp.path().join("installs"))
        .stdin(std::process::Stdio::from(slave.try_clone().unwrap()))
        .stdout(std::process::Stdio::from(slave.try_clone().unwrap()))
        .stderr(std::process::Stdio::from(slave));
    let mut child = command.spawn().unwrap();
    use std::io::{Read, Write};
    let mut captured = Vec::new();
    let prompt_marker = b"[y/N]:";
    let mut answered = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status;
    loop {
        loop {
            let mut bytes = [0; 256];
            match master.read(&mut bytes) {
                Ok(0) => break,
                Ok(count) => {
                    captured.extend_from_slice(&bytes[..count]);
                    if !answered
                        && captured
                            .windows(prompt_marker.len())
                            .any(|window| window == prompt_marker)
                    {
                        master.write_all(b"y\n").unwrap();
                        master.flush().unwrap();
                        answered = true;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) if error.raw_os_error() == Some(5) => break,
                Err(error) => panic!("reading PTY failed: {error}"),
            }
        }
        if let Some(exit_status) = child.try_wait().unwrap() {
            status = exit_status;
            break;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            panic!(
                "terminal command timed out: {}",
                String::from_utf8_lossy(&captured)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        status.success(),
        "terminal output={}",
        String::from_utf8_lossy(&captured)
    );
    assert!(answered, "confirmation prompt was not observed");
    assert!(!archive.exists());
    assert!(String::from_utf8_lossy(&captured).contains("[y/N]:"));
}

#[test]
fn doctor_creates_state_only_under_isolated_root() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(temp.path().join("data/shims").is_dir());
    assert!(temp.path().join("cache/downloads").is_dir());
    assert!(temp.path().join("config").is_dir());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(
        "node, npm, go, python, java, maven, gradle, kotlin, rust, pnpm, yarn, deno, bun"
    ));
}

#[test]
fn lock_records_project_tools_and_leaves_global_pins_out() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    // The global layer pins a different tool, and a *different version* of the
    // one the project pins. Both must stay out of the project's lock: it is
    // committed alongside `osdk.toml`, so a global pin leaking in would make one
    // machine's configuration everybody else's locked truth.
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\ngo = \"1.26.5\"\n",
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\npython = \"3.14\"\n").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "lock"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(
        lockfile.contains(&format!("[platforms.{}.tools.python]", platform_key())),
        "project pin is missing from the lock: {lockfile}"
    );
    assert!(
        lockfile.contains("request = \"3.14\""),
        "lock did not record the project's requested spec: {lockfile}"
    );
    // A tool only the global config names must not appear at all. This is the
    // assertion the defect trips: before the fix the lock named every global
    // pin, so a project pinning one tool produced a lock naming all of them.
    assert!(
        !lockfile.contains("tools.go"),
        "global-only pin leaked into the project lock: {lockfile}"
    );
}

#[test]
fn bare_project_install_does_not_enumerate_unrelated_global_tools() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\npython = \"3.14.7\"\n",
    )
    .unwrap();
    // A project config establishes project scope without declaring any tools.
    std::fs::write(project.join("osdk.toml"), "[settings]\njobs = 1\n").unwrap();

    // Make the global pin a genuine installed version. Before the scope fix,
    // the project install succeeds but prints this unrelated global tool as
    // already installed; after the fix the request never reaches installation.
    let installed = temp.path().join("installs/python/3.14.7");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(installed.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "install", "--no-deps"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("nothing to install"), "{stdout}");
    assert!(
        !stdout.contains("python@3.14.7"),
        "global-only tool leaked into project install: {stdout}"
    );
}

#[test]
fn bare_install_warns_about_tools_entries_that_name_no_backend() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\ntypo-tool = \"1.2.3\"\n",
    )
    .unwrap();

    let output = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "install", "--no-deps"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("ignoring [tools] entry `typo-tool = \"1.2.3\"`"),
        "unresolvable entry was dropped silently: {stderr}"
    );
}

#[test]
fn lock_still_records_a_global_tool_when_it_is_named_explicitly() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\npython = \"3.14\"\n",
    )
    .unwrap();
    // No project config at all: the only pin is global. Naming it on the command
    // line is an instruction, so filtering must not swallow it -- otherwise
    // `osdk lock python` would silently write an empty lock.
    let output = run_isolated_in(temp.path(), &project, &["--offline", "lock", "python"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(
        lockfile.contains(&format!("[platforms.{}.tools.python]", platform_key())),
        "explicit operand was filtered out of the lock: {lockfile}"
    );
}

#[test]
fn missing_platform_package_manager_lock_inherits_manager_and_runtime_versions() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\npnpm = \"9\"\n").unwrap();
    let other_platform = if platform_key() == "macos-arm64" {
        "linux-x64"
    } else {
        "macos-arm64"
    };
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            r#"schema = 4

[platforms.{other_platform}.tools.node]
request = "latest"
version = "22.23.3"

[platforms.{other_platform}.tools.pnpm]
request = "9"
version = "9.15.9"
"#,
        ),
    )
    .unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "lock"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let lock: toml::Value = std::fs::read_to_string(project.join("osdk.lock"))
        .unwrap()
        .parse()
        .unwrap();
    let tools = &lock["platforms"][platform_key()]["tools"];
    assert_eq!(tools["pnpm"]["request"].as_str(), Some("9"));
    assert_eq!(tools["pnpm"]["version"].as_str(), Some("9.15.9"));
    assert_eq!(tools["node"]["request"].as_str(), Some("latest"));
    assert_eq!(tools["node"]["version"].as_str(), Some("22.23.3"));
}

#[test]
fn missing_current_platform_lock_inherits_version_but_resolves_local_artifact() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\npython = \"3.14\"\n").unwrap();
    let other_platform = if platform_key() == "macos-arm64" {
        "linux-x64"
    } else {
        "macos-arm64"
    };
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            r#"schema = 4

[platforms.{other_platform}.tools.python]
request = "3.14"
version = "3.14.7"

[platforms.{other_platform}.tools.python.artifact]
url = "https://example.test/python-other-platform.tar.gz"
file_name = "python-other-platform.tar.gz"
checksum = "sha256:{}"
"#,
            "a".repeat(64)
        ),
    )
    .unwrap();
    let installed = temp.path().join("installs/python/3.14.7");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(installed.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let lock: toml::Value = std::fs::read_to_string(project.join("osdk.lock"))
        .unwrap()
        .parse()
        .unwrap();
    let current = &lock["platforms"][platform_key()]["tools"]["python"];
    assert_eq!(current["request"].as_str(), Some("3.14"));
    assert_eq!(current["version"].as_str(), Some("3.14.7"));
    assert!(current.get("artifact").is_none());
    assert_eq!(
        lock["platforms"][other_platform]["tools"]["python"]["artifact"]["file_name"].as_str(),
        Some("python-other-platform.tar.gz")
    );
}

#[test]
fn lock_resolves_static_python_versions_offline() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\npython = \"3.14\"\n").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "lock"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lockfile.contains("request = \"3.14\""));
    assert!(lockfile.contains("version = \"3.14.7\""));
    assert!(lockfile.contains(&format!("[platforms.{}.tools.python]", platform_key())));
}

#[test]
fn package_json_node_range_is_discovered_with_documented_priority() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"engines":{"node":">=20 <23"}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\nnode = \"18\"\n",
    )
    .unwrap();
    std::fs::write(project.join(".node-version"), "21.7.3\n").unwrap();
    let install = temp.path().join("installs/node/21.7.3");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let current = run_isolated_in(temp.path(), &project, &["current", "node"]);
    assert!(current.status.success());
    assert!(String::from_utf8_lossy(&current.stdout).contains("21.7.3"));

    std::fs::remove_file(project.join(".node-version")).unwrap();
    let current = run_isolated_in(temp.path(), &project, &["current", "node"]);
    assert!(current.status.success());
    assert!(String::from_utf8_lossy(&current.stdout).contains(">=20 <23"));

    std::fs::write(
        project.join("package.json"),
        r#"{"engines":{"node":"not-a-range"}}"#,
    )
    .unwrap();
    let invalid = run_isolated_in(temp.path(), &project, &["lock"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid semver range"));
}

#[cfg(unix)]
#[test]
fn python_find_reports_managed_path_and_system_layers() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let managed = temp.path().join("installs/python/pypy-3.11.15/bin/pypy3");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::write(&managed, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&managed, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        temp.path()
            .join("installs/python/pypy-3.11.15/.osdk-complete"),
        b"",
    )
    .unwrap();

    let path_bin = temp.path().join("path-bin");
    std::fs::create_dir_all(&path_bin).unwrap();
    let path_python = path_bin.join("python3");
    std::fs::write(&path_python, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&path_python, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_value = path_bin.to_string_lossy().into_owned();
    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["python", "find", "pypy-3.11"],
        &[("PATH", &path_value)],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("managed\tpypy-3.11.15"));
    assert!(stdout.contains(&managed.display().to_string()));
    assert!(stdout.contains("path\t-\t"));
    assert!(stdout.contains(&path_python.display().to_string()));
}

#[test]
fn offline_node_cache_miss_names_the_archive_and_explains_how_to_fetch_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let name = node_archive_name("22.11.0");
    let downloads = root.join("cache/downloads/node/22.11.0");
    let partial = downloads.join(format!("{name}.partial"));
    let metadata = downloads.join(format!("{name}.partial.json"));
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(&partial, b"partial").unwrap();
    std::fs::write(
        &metadata,
        br#"{"url":"https://example.test/?token=secret"}"#,
    )
    .unwrap();

    for (lang, hint) in [("en", "without --offline"), ("zh", "去掉 --offline")] {
        let output = run_isolated(
            root,
            &["--lang", lang, "--offline", "install", "node@22.11.0"],
        );
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        for detail in ["node@22.11.0", &name, hint, "OSDK_OFFLINE=false"] {
            assert!(error.contains(detail), "{error}");
        }
        assert!(!error.contains("secret"), "{error}");
        assert!(!downloads.join(&name).exists());
        assert!(!root.join("installs/node/22.11.0").exists());
        assert_eq!(std::fs::read(&partial).unwrap(), b"partial");
        assert!(metadata.exists());
    }
}

fn node_archive_name(version: &str) -> String {
    let platform = osdk_core::platform::Platform::current();
    let os = platform.os.node_token();
    let arch = platform.arch.node_token();
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    format!("node-v{version}-{os}-{arch}.{extension}")
}

#[test]
fn failed_force_keeps_the_previous_archive_install() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let install = root.join("installs/node/99.2.3");
    let archive = root.join("cache/downloads/node/99.2.3/fixture.zip");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode = \"99.2.3\"\n").unwrap();
    let lock = root.join("osdk.lock");
    std::fs::write(
        &lock,
        format!(
            r#"schema = 4
[platforms.{platform}.tools.node]
request = "99.2.3"
version = "99.2.3"
[platforms.{platform}.tools.node.artifact]
url = "http://127.0.0.1:1/fixture.zip?token=private-source"
file_name = "fixture.zip"
"#,
            platform = platform_key()
        ),
    )
    .unwrap();
    let bin = if cfg!(windows) {
        "node.exe"
    } else {
        "bin/node"
    };
    let write_archive = |contents: &[u8], invalid_npmrc: bool| {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        zip.start_file(
            format!("package/{bin}"),
            zip::write::SimpleFileOptions::default().unix_permissions(0o755),
        )
        .unwrap();
        zip.write_all(contents).unwrap();
        if invalid_npmrc {
            let prefix = if cfg!(windows) {
                "package"
            } else {
                "package/lib"
            };
            zip.start_file(
                format!("{prefix}/node_modules/npm/npmrc"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(&[0xff]).unwrap();
        }
        zip.finish().unwrap();
    };
    write_archive(b"old node", false);
    let installed = run_isolated(root, &["--offline", "install"]);
    assert!(installed.status.success(), "{installed:?}");
    let snapshot = || {
        [
            bin,
            ".osdk-manifest.json",
            ".osdk-artifact.json",
            ".osdk-complete",
        ]
        .map(|file| std::fs::read(install.join(file)).unwrap())
    };
    let old = snapshot();
    let pinned = std::fs::read(&lock).unwrap();
    std::fs::remove_file(&archive).unwrap();
    for cached in [false, true] {
        if cached {
            std::fs::write(&archive, b"broken archive").unwrap();
        }
        let output = run_isolated(root, &["--offline", "install", "--force"]);
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains(if cached { "zip open" } else { "cache miss" }),
            "{error}"
        );
        assert!(!error.contains("private-source"), "{error}");
        assert_eq!(std::fs::read(&lock).unwrap(), pinned);
        assert!(
            install.join(".osdk-complete").is_file(),
            "a failed replacement invalidated the previous install"
        );
        assert_eq!(snapshot(), old);
        let reuse = run_isolated(root, &["--offline", "install", "node@99.2.3"]);
        assert!(
            reuse.status.success()
                && String::from_utf8_lossy(&reuse.stdout).contains("already installed"),
            "{reuse:?}"
        );
        if cached {
            assert_eq!(std::fs::read(&archive).unwrap(), b"broken archive");
        }
    }
    // This failure happens after publication to the final path. Node
    // removes its candidate when post-install configuration fails.
    write_archive(b"broken npm defaults", true);
    let output = run_isolated(root, &["--offline", "install", "--force"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("npmrc"),
        "{output:?}"
    );
    assert_eq!(snapshot(), old);
    assert_eq!(std::fs::read(&lock).unwrap(), pinned);

    write_archive(b"new node", false);
    let output = run_isolated(root, &["--offline", "install", "--force"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(std::fs::read(install.join(bin)).unwrap(), b"new node");
    let verify = run_isolated(root, &["--offline", "doctor", "--verify", "--tool", "node"]);
    assert!(
        verify.status.success()
            && String::from_utf8_lossy(&verify.stdout).contains("checked 1 install(s), 0 changed"),
        "{verify:?}"
    );
}

#[test]
fn offline_node_requires_a_command_before_publishing_a_fresh_install() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let version = "99.2.3";
    let cache = root.join("cache/downloads/node").join(version);
    std::fs::create_dir_all(&cache).unwrap();
    let archive = cache.join(node_archive_name(version));
    let command = if cfg!(windows) {
        "node.exe"
    } else {
        "bin/node"
    };
    let directory = format!("{command}/child");
    for entry in [
        None,
        Some(("README", "no command", 0o644)),
        Some((directory.as_str(), "child", 0o755)),
        Some((command, "", 0o755)),
        #[cfg(unix)]
        Some((command, "no execute bit", 0o644)),
        #[cfg(unix)]
        Some((command, "only group and others can execute", 0o655)),
        #[cfg(unix)]
        Some((command, "only the owner can execute", 0o700)),
    ] {
        #[cfg(unix)]
        if matches!(entry, Some((_, _, 0o655))) {
            use std::os::unix::fs::MetadataExt;
            // A privileged owner can execute a file with only group/other x.
            if root.metadata().unwrap().uid() == 0 {
                continue;
            }
        }
        // Each archive is complete and extractable. No checksum is required.
        let file = std::fs::File::create(&archive).unwrap();
        #[cfg(windows)]
        {
            let mut zip = zip::ZipWriter::new(file);
            if let Some((name, text, mode)) = entry {
                zip.start_file(
                    format!("node/{name}"),
                    zip::write::SimpleFileOptions::default().unix_permissions(mode),
                )
                .unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        #[cfg(unix)]
        {
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::none());
            let mut tar = tar::Builder::new(encoder);
            if let Some((name, text, mode)) = entry {
                let mut header = tar::Header::new_gnu();
                header.set_size(text.len() as u64);
                header.set_mode(mode);
                header.set_cksum();
                tar.append_data(&mut header, format!("node/{name}"), text.as_bytes())
                    .unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
        }
        let before = std::fs::read(&archive).unwrap();
        let output = run_isolated(root, &["--offline", "install", "node@99.2.3"]);
        #[cfg(unix)]
        if matches!(entry, Some((_, _, 0o700))) {
            assert!(output.status.success(), "{output:?}");
            assert!(root.join("installs/node/99.2.3/.osdk-complete").is_file());
            continue;
        }
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{entry:?}: {output:?}");
        assert!(
            error.contains("node@99.2.3") && error.contains(command),
            "{error}"
        );
        assert_eq!(std::fs::read(&archive).unwrap(), before);
        assert!(!root.join("installs/node/99.2.3").exists());
    }
}

#[test]
fn lock_preserves_artifact_while_a_fixed_install_is_publishing() {
    use osdk_core::lock::FileLock;
    use osdk_core::store::manifest::Manifest;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lock = root.join("osdk.lock");
    let node = root.join("installs/node");
    let install = node.join("99.2.3");
    let version_lock = node.join(".locks/99.2.3.lock");
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode = \"99.2.3\"\n").unwrap();
    let run = || run_isolated(root, &["--offline", "lock"]);

    // Resolving a version with no installation must not create install locks.
    let absent = run();
    assert!(absent.status.success(), "{absent:?}");
    assert!(!node.join(".locks").exists());
    assert!(!std::fs::read_to_string(&lock)
        .unwrap()
        .contains(".artifact]"));
    let pinned = format!(
        r#"schema = 4
[platforms.{platform}.tools.node]
request = "99.2.3"
version = "99.2.3"
[platforms.{platform}.tools.node.artifact]
url = "http://127.0.0.1:1/fixture.zip"
file_name = "fixture.zip"
"#,
        platform = platform_key()
    );
    std::fs::write(&lock, &pinned).unwrap();
    let publisher = FileLock::acquire(&version_lock).unwrap();
    std::fs::create_dir_all(&install).unwrap();
    Manifest::new("node", "99.2.3", "auto")
        .save(&install)
        .unwrap();
    let busy = run();
    assert!(!busy.status.success(), "{busy:?}");
    assert!(
        String::from_utf8_lossy(&busy.stderr).contains("installation is in progress"),
        "{busy:?}"
    );
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), pinned);

    // A leftover lock file alone is normal, including for old installs
    // with no recorded receipt.
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    drop(publisher);
    assert!(version_lock.is_file());
    let complete = run();
    assert!(complete.status.success(), "{complete:?}");
    assert!(!std::fs::read_to_string(&lock)
        .unwrap()
        .contains(".artifact]"));
}

#[test]
fn offline_node_archive_receipt_is_checked_before_lock_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let version = "99.2.3";
    let lock = root.join("osdk.lock");
    let install = root.join("installs/node").join(version);
    let cache = root.join("cache/downloads/node").join(version);
    let receipt = install.join(".osdk-artifact.json");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        root.join("osdk.toml"),
        format!("[tools]\nnode = \"{version}\"\n"),
    )
    .unwrap();
    std::fs::write(
        &lock,
        format!(
            r#"schema = 4
[platforms.{platform}.tools.node]
request = "{version}"
version = "{version}"
[platforms.{platform}.tools.node.artifact]
url = "http://127.0.0.1:1/fixture.zip"
file_name = "fixture.zip"
"#,
            platform = platform_key()
        ),
    )
    .unwrap();
    // A locked download must pass the same command check before publication.
    let pinned = std::fs::read(&lock).unwrap();
    zip::ZipWriter::new(std::fs::File::create(cache.join("fixture.zip")).unwrap())
        .finish()
        .unwrap();
    let rejected = run_isolated(root, &["--offline", "install"]);
    assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("node@99.2.3"));
    assert_eq!(std::fs::read(&lock).unwrap(), pinned);
    assert!(!install.exists());
    {
        let mut zip =
            zip::ZipWriter::new(std::fs::File::create(cache.join("fixture.zip")).unwrap());
        let (binary, npm) = if cfg!(windows) {
            ("node.exe", "node_modules/npm/package.json")
        } else {
            ("bin/node", "lib/node_modules/npm/package.json")
        };
        for name in [binary, npm] {
            zip.start_file(
                format!("node/{name}"),
                zip::write::SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
            zip.write_all(b"{}").unwrap();
        }
        zip.finish().unwrap();
    }
    let installed = run_isolated(root, &["--offline", "install"]);
    assert!(installed.status.success(), "{installed:?}");
    std::fs::remove_dir_all(&cache).unwrap();
    let verify = || {
        let output = run_isolated(root, &["--offline", "doctor", "--verify", "--tool", "node"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(verify().contains("checked 1 install(s), 0 changed"));
    let locked = run_isolated(root, &["--offline", "lock"]);
    assert!(locked.status.success(), "{locked:?}");
    let good = std::fs::read_to_string(&lock).unwrap();
    assert!(good.contains("fixture.zip"), "{good}");

    let original = std::fs::read(&receipt).unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&original).unwrap();
    changed["url"] = "http://127.0.0.1:1/fixture.zip?token=private-receipt".into();
    std::fs::write(&receipt, serde_json::to_vec_pretty(&changed).unwrap()).unwrap();
    for drift in ["contents changed", "missing"] {
        let report = verify();
        assert!(
            report.contains(&format!(".osdk-artifact.json: {drift}")),
            "{report}"
        );
        assert!(report.contains("osdk install --force node@99.2.3"));
        assert!(!report.contains("private-receipt"));
        let failed = run_isolated(root, &["--offline", "lock"]);
        assert!(!failed.status.success(), "{failed:?}");
        let message = String::from_utf8(failed.stderr).unwrap();
        assert!(
            message.contains(".osdk-artifact.json") && message.contains("osdk install --force"),
            "{message}"
        );
        assert!(!message.contains("private-receipt"), "{message}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), good);
        let reuse = run_isolated(root, &["--offline", "install"]);
        assert!(reuse.status.success(), "{reuse:?}");
        if receipt.exists() {
            std::fs::remove_file(&receipt).unwrap();
        }
    }
    std::fs::write(receipt, original).unwrap();
    assert!(verify().contains("checked 1 install(s), 0 changed"));

    // A killed installer leaves the new receipt and its hash in agreement
    // but never publishes the completion marker.
    let marker = install.join(".osdk-complete");
    std::fs::remove_file(&marker).unwrap();
    for directory in [false, true] {
        if directory {
            std::fs::create_dir(&marker).unwrap();
        }
        let failed = run_isolated(root, &["--offline", "lock"]);
        assert!(!failed.status.success(), "{failed:?}");
        assert!(
            String::from_utf8_lossy(&failed.stderr).contains(".osdk-complete"),
            "{failed:?}"
        );
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), good);
    }
    std::fs::remove_dir(&marker).unwrap();
    std::fs::write(&marker, b"").unwrap();
    assert!(run_isolated(root, &["--offline", "lock"]).status.success());
}

#[test]
fn offline_node_extraction_failure_names_the_archive_and_keeps_the_cache() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let name = node_archive_name("22.11.0");
    let downloads = root.join("cache/downloads/node/22.11.0");
    let archive = downloads.join(&name);
    let source = downloads.join(format!("{name}.source-url"));
    let url = b"https://example.test/archive?token=secret";
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(&source, url).unwrap();

    for (bytes, lang, state, hint) in [
        (&b""[..], "en", "did not download", "without --offline"),
        (&[0x41; 300][..], "zh", "不会重新下载", "去掉 --offline"),
    ] {
        std::fs::write(&archive, bytes).unwrap();
        let output = run_isolated(
            root,
            &["--lang", lang, "-v", "--offline", "install", "node@22.11.0"],
        );
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        let cause = if cfg!(windows) {
            "zip open"
        } else {
            "failed to iterate over archive"
        };
        for detail in ["node@22.11.0", &name, state, hint, cause] {
            assert!(error.contains(detail), "{error}");
        }
        assert!(!error.contains("secret"), "{error}");
        assert_eq!(std::fs::read(&archive).unwrap(), bytes);
        assert_eq!(std::fs::read(&source).unwrap(), url);
        assert!(!root.join("installs/node/22.11.0").exists());
    }
}

#[test]
fn offline_locked_archive_hides_url_suffixes_without_changing_cache_identity() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let platform = platform_key();
    // Windows cannot store '?' in a filename, but accepts a URL fragment.
    let marker = if cfg!(windows) { '#' } else { '?' };
    let name = format!("fixture.zip{marker}token=private-name&filename=fixture.zip");
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode = \"22.11.0\"\n").unwrap();
    std::fs::write(
        root.join("osdk.lock"),
        format!(
            r#"schema = 4
[platforms.{platform}.tools.node]
request = "22.11.0"
version = "22.11.0"
[platforms.{platform}.tools.node.artifact]
url = "https://example.test/fixture.zip?token=private-url"
file_name = "{name}"
"#
        ),
    )
    .unwrap();
    let downloads = root.join("cache/downloads/node/22.11.0");
    std::fs::create_dir_all(&downloads).unwrap();
    let archive = downloads.join(&name);
    for (cached, expected) in [(false, "offline artifact cache miss"), (true, "zip open")] {
        if cached {
            std::fs::write(&archive, b"incomplete").unwrap();
        }
        let output = run_isolated(root, &["--offline", "-v", "install"]);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("node@22.11.0 (fixture.zip)"), "{error}");
        assert!(!error.contains("private-"), "{error}");
        assert!(!downloads.join("fixture.zip").exists());
        assert_eq!(archive.exists(), cached);
    }
    assert_eq!(std::fs::read(archive).unwrap(), b"incomplete");
}

#[test]
fn node_cross_arch_lock_uses_target_platform_and_install_rejects_execution() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let target_arch = if cfg!(target_arch = "aarch64") {
        "x64"
    } else {
        "arm64"
    };
    let target_key = platform_key().replacen(
        if cfg!(target_arch = "aarch64") {
            "arm64"
        } else if cfg!(target_arch = "x86_64") {
            "x64"
        } else if cfg!(target_arch = "x86") {
            "x86"
        } else {
            "arm"
        },
        target_arch,
        1,
    );
    let lock = run_isolated_in(
        temp.path(),
        &project,
        &[
            "--offline",
            "lock",
            "node@20.11.1",
            "-o",
            &format!("arch={target_arch}"),
        ],
    );
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lockfile.contains(&format!("[platforms.{target_key}.tools.node]")));
    assert!(lockfile.contains(&format!("arch = \"{target_arch}\"")));

    let install = run_isolated(
        temp.path(),
        &[
            "--offline",
            "install",
            "node@20.11.1",
            "-o",
            &format!("arch={target_arch}"),
        ],
    );
    assert!(!install.status.success());
    assert!(String::from_utf8_lossy(&install.stderr).contains("cross-architecture"));
}

#[test]
fn outdated_reports_missing_static_resolution() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(temp.path(), &["--offline", "outdated", "python@3.14"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "python - -> 3.14.7"
    );
}

#[test]
fn completions_emit_target_shell_script() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(temp.path(), &["completions", "bash"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("_osdk"));
    assert!(stdout.contains("complete"));

    // `activate pwsh` is the documented spelling; completions accept it too.
    let pwsh = run_isolated(temp.path(), &["completions", "pwsh"]);
    assert!(
        pwsh.status.success(),
        "{}",
        String::from_utf8_lossy(&pwsh.stderr)
    );
    assert!(String::from_utf8_lossy(&pwsh.stdout).contains("Register-ArgumentCompleter"));
}

#[test]
fn self_upgrade_dry_run_preserves_the_install_directory() {
    use osdk_core::pipeline::{verify::hash_file, HashAlgo};
    use osdk_core::self_update::CURRENT_VERSION;
    use std::env::consts::EXE_SUFFIX;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let install = root.join("bin");
    let project = root.join("project");
    std::fs::create_dir(&install).unwrap();
    std::fs::create_dir(&project).unwrap();

    let program = install.join(format!("osdk{EXE_SUFFIX}"));
    let shim = install.join(format!("osdk-shim{EXE_SUFFIX}"));
    std::fs::copy(osdk(), &program).unwrap();
    std::fs::write(&shim, b"installed shim fixture").unwrap();
    std::fs::write(program.with_extension("osdk-old-424242"), b"old osdk").unwrap();
    std::fs::write(shim.with_extension("osdk-old-424242"), b"old shim").unwrap();

    let snapshot = || {
        std::fs::read_dir(&install)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let hash = hash_file(&entry.path(), HashAlgo::Sha256).unwrap();
                (entry.file_name(), hash)
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();

    for (version, expected) in [
        (
            "0.0.99",
            "would upgrade to osdk 0.0.99; rerun without --dry-run to apply".to_owned(),
        ),
        (
            CURRENT_VERSION,
            format!("osdk {CURRENT_VERSION} is already the newest version"),
        ),
    ] {
        let mut command = isolated_command(root, &project, &program);
        command.env("OSDK_LANG", "en").args([
            "--offline",
            "self",
            "upgrade",
            "--dry-run",
            "--version",
            version,
        ]);
        let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{}: {stderr}", output.status);
        assert!(stderr.is_empty(), "{stderr}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.lines().any(|line| line == expected), "{stdout}");
        assert_eq!(
            snapshot(),
            before,
            "preview for {version} changed installed files"
        );
    }
}

#[test]
fn self_upgrade_offline_reports_the_blocker_without_touching_the_binaries() {
    // `self upgrade` replaces the running programs, so the failure mode that
    // matters most is a half-applied upgrade. Offline is the cheapest way to
    // make the download fail deterministically: the command must refuse before
    // it writes anything next to the binaries.
    let temp = tempfile::tempdir().unwrap();
    let install_dir = osdk().parent().unwrap().to_path_buf();
    let before = installed_program_snapshot(&install_dir);

    let output = run_isolated(temp.path(), &["--offline", "self", "upgrade"]);
    assert!(
        !output.status.success(),
        "offline upgrade unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("offline"),
        "offline upgrade must explain the blocker, got: {stderr}"
    );
    assert_eq!(
        installed_program_snapshot(&install_dir),
        before,
        "a failed upgrade must leave the installed programs untouched"
    );
}

#[cfg(unix)]
#[test]
fn self_upgrade_has_no_orphan_progress_line_in_a_real_terminal() {
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let install = root.join("bin");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    let asset =
        osdk_core::self_update::asset_name(osdk_core::platform::Platform::current()).unwrap();
    let payload = b"new release fixture";
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    let mut archive = tar::Builder::new(encoder);
    for name in ["osdk", "osdk-shim"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, format!("release/{name}"), &payload[..])
            .unwrap();
    }
    let archive = archive.into_inner().unwrap().finish().unwrap();
    let checksum =
        osdk_core::pipeline::verify::hash_bytes(&archive, osdk_core::pipeline::HashAlgo::Sha256);
    let checksums = format!("{checksum}  {asset}\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        format!(
            "[sources.self]\npin = \"fixture\"\ndisable = [\"github\", \"ghproxy\"]\n\
             [[sources.self.custom]]\nid = \"fixture\"\nkind = \"custom\"\n\
             download_url = \"http://{}/\"\n",
            listener.local_addr().unwrap()
        ),
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        for _ in 0..4 {
            let mut stream = accept_fixture_connection(&listener, "self upgrade");
            stream
                .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            let body = if request.contains("/SHA256SUMS ") {
                checksums.as_bytes()
            } else {
                assert!(request.contains(&format!("/v9.9.9/{asset} ")), "{request}");
                &archive
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            for chunk in body.chunks(1024) {
                stream.write_all(chunk).unwrap();
                stream.flush().unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });

    for quiet in [false, true] {
        // Self upgrade replaces its own executable: never run it in the real
        // installation or Cargo's build output directory.
        std::fs::copy(osdk(), install.join("osdk")).unwrap();
        std::fs::write(install.join("osdk-shim"), b"old shim").unwrap();
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 40,
            ws_col: 160,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size,
                )
            },
            0
        );
        let mut terminal = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        let flags = unsafe { libc::fcntl(terminal.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe {
                libc::fcntl(
                    terminal.as_raw_fd(),
                    libc::F_SETFL,
                    flags | libc::O_NONBLOCK,
                )
            },
            0
        );
        let stdout = root.join("stdout");
        let mut command = Command::new(install.join("osdk"));
        command.args(["self", "upgrade", "--version", "9.9.9"]);
        if quiet {
            command.arg("--quiet");
        }
        let mut child = command
            .current_dir(root)
            .env_clear()
            .env("HOME", root.join("home"))
            .env("PATH", "")
            .env("TERM", "xterm")
            .env("OSDK_DATA_DIR", root.join("data"))
            .env("OSDK_CONFIG_DIR", root.join("config"))
            .env("OSDK_CACHE_DIR", root.join("cache"))
            .env("OSDK_STORE_DIR", root.join("store"))
            .env("OSDK_INSTALL_DIR", root.join("installs"))
            .stdout(File::create(&stdout).unwrap())
            .stderr(Stdio::from(slave.try_clone().unwrap()))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + ISOLATED_COMMAND_TIMEOUT;
        let mut captured = Vec::new();
        let status = loop {
            // Drain while the child is running too, so terminal backpressure
            // cannot stall it. Retain the last slave until capture is complete
            // because macOS otherwise discards unread PTY output.
            let mut buffer = [0; 8192];
            loop {
                match terminal.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => captured.extend_from_slice(&buffer[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => panic!("terminal read: {e}"),
                }
            }
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("self upgrade timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // The exit can race the final read; drain once more with the slave open.
        let mut buffer = [0; 8192];
        while let Ok(n) = terminal.read(&mut buffer) {
            if n == 0 {
                break;
            }
            captured.extend_from_slice(&buffer[..n]);
        }
        drop(slave);
        let output = std::fs::read_to_string(stdout).unwrap();
        let stderr = String::from_utf8_lossy(&captured);
        assert!(
            status.success() && output.contains("9.9.9"),
            "{output}\n{stderr}"
        );
        if quiet {
            assert!(
                captured.is_empty(),
                "quiet upgrade drew progress: {stderr:?}"
            );
        } else {
            assert!(
                stderr.matches("osdk@9.9.9").count() >= 2,
                "must observe actual progress updates: {stderr:?}"
            );
            assert!(
                !stderr.contains("[------------------------------] 0 B/"),
                "orphan zero-progress bar: {stderr:?}"
            );
        }
        for name in ["osdk", "osdk-shim"] {
            assert_eq!(std::fs::read(install.join(name)).unwrap(), payload);
        }
    }
    server.join().unwrap();
}

#[test]
fn self_upgrade_help_documents_the_mirror_choice_in_both_languages() {
    let temp = tempfile::tempdir().unwrap();

    let english = run_isolated(temp.path(), &["self", "upgrade", "--help"]);
    assert!(
        english.status.success(),
        "{}",
        String::from_utf8_lossy(&english.stderr)
    );
    let english = String::from_utf8(english.stdout).unwrap();
    for expected in ["--version", "--dry-run", "--force", "osdk-shim", "mirror"] {
        assert!(english.contains(expected), "missing {expected}: {english}");
    }

    let chinese = run_isolated(temp.path(), &["--lang", "zh", "self", "upgrade", "--help"]);
    assert!(
        chinese.status.success(),
        "{}",
        String::from_utf8_lossy(&chinese.stderr)
    );
    let chinese = String::from_utf8(chinese.stdout).unwrap();
    assert!(chinese.contains("镜像"), "{chinese}");
    assert!(!chinese.contains("help.self."), "{chinese}");
}

#[test]
fn self_is_a_configurable_download_source_of_its_own() {
    // The upgrade path must be steerable the same way a tool download is, and
    // must not share state with a `github:` install of the same repository.
    let temp = tempfile::tempdir().unwrap();

    let listed = run_isolated(temp.path(), &["source", "list", "self"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed = String::from_utf8(listed.stdout).unwrap();
    assert!(listed.contains("github"), "{listed}");
    assert!(listed.contains("ghproxy"), "{listed}");

    let pinned = run_isolated(temp.path(), &["source", "pin", "self", "ghproxy"]);
    assert!(
        pinned.status.success(),
        "{}",
        String::from_utf8_lossy(&pinned.stderr)
    );
    let config = std::fs::read_to_string(temp.path().join("config/config.toml")).unwrap();
    assert!(config.contains("[sources.self]"), "{config}");
    assert!(config.contains("pin = \"ghproxy\""), "{config}");

    let unknown = run_isolated(temp.path(), &["source", "pin", "self", "nope"]);
    assert!(!unknown.status.success());
}

/// File name plus length for every program beside the test binary, which is
/// enough to notice a replacement without depending on content.
fn installed_program_snapshot(dir: &Path) -> Vec<(String, u64)> {
    let mut snapshot: Vec<(String, u64)> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("osdk") {
                return None;
            }
            Some((name, entry.metadata().ok()?.len()))
        })
        .collect();
    snapshot.sort();
    snapshot
}

#[test]
fn deactivate_emits_shell_restoration_code() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(temp.path(), &["deactivate", "bash"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("unset -f _osdk_hook"));
    assert!(stdout.contains("OSDK_ADDED_PATH"));
}

#[test]
fn version_aliases_chain_canonicalize_and_unset() {
    let temp = tempfile::tempdir().unwrap();
    let install = temp.path().join("installs/node/20.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    for args in [
        ["alias", "set", "nodejs", "default", "20.0.0"],
        ["alias", "set", "node", "maintenance", "default"],
    ] {
        let output = run_isolated(temp.path(), &args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let config = std::fs::read_to_string(temp.path().join("config/config.toml")).unwrap();
    assert!(config.contains("[alias.tools.node]"));
    assert!(config.contains("default = \"20.0.0\""));
    assert!(config.contains("maintenance = \"default\""));

    let output = run_isolated(temp.path(), &["--offline", "install", "node@maintenance"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let list = run_isolated(temp.path(), &["alias", "list", "node"]);
    let stdout = String::from_utf8(list.stdout).unwrap();
    assert!(stdout.contains("node default = 20.0.0"));
    assert!(stdout.contains("node maintenance = default"));

    let unset = run_isolated(temp.path(), &["alias", "unset", "node", "maintenance"]);
    assert!(unset.status.success());
    let config = std::fs::read_to_string(temp.path().join("config/config.toml")).unwrap();
    assert!(!config.contains("maintenance"));
}

#[test]
fn editing_a_legacy_tool_alias_migrates_it_to_the_canonical_namespace() {
    let temp = tempfile::tempdir().unwrap();
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let path = config_dir.join("config.toml");
    std::fs::write(&path, "[aliases.node]\nold = \"20\"\n").unwrap();

    let output = run_isolated(temp.path(), &["alias", "set", "node", "current-work", "22"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let config = std::fs::read_to_string(path).unwrap();
    assert!(config.contains("[alias.tools.node]"), "{config}");
    assert!(config.contains("old = \"20\""), "{config}");
    assert!(config.contains("current-work = \"22\""), "{config}");
    assert!(!config.contains("[aliases"), "{config}");
}

#[test]
fn config_migrate_previews_then_rewrites_only_legacy_domain_sections() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("osdk.toml");
    let legacy = r#"# retained
[containers]
runtime = "auto"
[task_config]
dir = "."
[aliases.node]
work = "20"
[syspkg.packages]
"apt:gcc" = { version = "latest", os = "windows" }
[tasks]
build = "echo build"
[models.demo]
source = "hf:owner/repo@main"
"#;
    std::fs::write(&path, legacy).unwrap();

    let preview = run_isolated(temp.path(), &["config", "migrate", "--dry-run"]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_stdout = String::from_utf8(preview.stdout).unwrap();
    for migration in [
        "[containers] -> [container]",
        "[task_config] -> [task]",
        "[aliases] -> [alias.tools]",
        "[syspkg] -> [sys.pkg]",
        "[sys.pkg.packages] -> [sys.pkg]",
    ] {
        assert!(preview_stdout.contains(migration), "{preview_stdout}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);

    let applied = run_isolated(temp.path(), &["config", "migrate"]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let migrated = std::fs::read_to_string(&path).unwrap();
    assert!(migrated.starts_with("# retained\n"), "{migrated}");
    assert!(migrated.contains("[container]"), "{migrated}");
    assert!(migrated.contains("[task]"), "{migrated}");
    assert!(migrated.contains("[alias.tools.node]"), "{migrated}");
    assert!(migrated.contains("\"apt:gcc\" = {"), "{migrated}");
    assert!(!migrated.contains("[sys.pkg.packages]"), "{migrated}");
    assert!(migrated.contains("[tasks]"), "{migrated}");
    assert!(migrated.contains("[models.demo]"), "{migrated}");
    assert!(!migrated.contains("[containers]"), "{migrated}");
    assert!(!migrated.contains("[task_config]"), "{migrated}");
    assert!(!migrated.contains("[aliases"), "{migrated}");
    assert!(!migrated.contains("[syspkg"), "{migrated}");

    let second = run_isolated(temp.path(), &["config", "migrate"]);
    assert!(second.status.success());
    assert!(String::from_utf8(second.stdout)
        .unwrap()
        .contains("already uses the canonical layout"));
}

#[test]
fn version_alias_cycles_and_reserved_names_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let reserved = run_isolated(temp.path(), &["alias", "set", "node", "latest", "20"]);
    assert!(!reserved.status.success());
    assert!(String::from_utf8_lossy(&reserved.stderr).contains("reserved"));

    let first = run_isolated(temp.path(), &["alias", "set", "node", "a", "b"]);
    assert!(first.status.success());
    let cycle = run_isolated(temp.path(), &["alias", "set", "node", "b", "a"]);
    assert!(!cycle.status.success());
    assert!(String::from_utf8_lossy(&cycle.stderr).contains("cycle"));
}

#[test]
fn global_upgrade_ignores_project_and_preserves_global_constraints() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // Even invalid/untrusted project config must have no effect on a global upgrade.
    std::fs::write(project.join("osdk.toml"), "[tools invalid project").unwrap();
    std::fs::write(project.join(".node-version"), "999.0.0").unwrap();
    std::fs::write(project.join("osdk.lock"), "project lock stays untouched").unwrap();
    let user_config = temp.path().join("config/config.toml");
    std::fs::create_dir_all(user_config.parent().unwrap()).unwrap();
    let excluded_os = if cfg!(windows) { "linux" } else { "windows" };
    let config = format!("[tools]\nnode = {{ version = \"1.0.0\", lazy = true }}\ngo = \"1.0.0\"\n\"github:excluded/tool\" = {{ version = \"latest\", when = {{ os = \"{excluded_os}\" }} }}\n");
    std::fs::write(&user_config, &config).unwrap();
    for tool in ["node", "go"] {
        let root = temp.path().join("installs").join(tool).join("1.0.0");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".osdk-complete"), b"").unwrap();
    }
    let output = run_isolated_in(temp.path(), &project, &["--offline", "upgrade", "-g"]);
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&user_config).unwrap(), config);
    assert_eq!(
        std::fs::read_to_string(project.join("osdk.lock")).unwrap(),
        "project lock stays untouched"
    );
    let lock: toml::Value =
        toml::from_str(&std::fs::read_to_string(temp.path().join("config/osdk.lock")).unwrap())
            .unwrap();
    let tools = lock["platforms"][platform_key()]["tools"]
        .as_table()
        .unwrap();
    assert_eq!(tools.len(), 2);
    for tool in ["node", "go"] {
        assert_eq!(tools[tool]["version"].as_str(), Some("1.0.0"));
    }
    std::fs::remove_file(temp.path().join("installs/go/1.0.0/.osdk-complete")).unwrap();
    let subset = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "upgrade", "-g", "node"],
    );
    assert!(
        subset.status.success(),
        "{}",
        String::from_utf8_lossy(&subset.stderr)
    );
    assert!(!temp
        .path()
        .join("installs/go/1.0.0/.osdk-complete")
        .exists());
    let after: toml::Value =
        toml::from_str(&std::fs::read_to_string(temp.path().join("config/osdk.lock")).unwrap())
            .unwrap();
    assert_eq!(
        after["platforms"][platform_key()]["tools"]["go"],
        tools["go"]
    );
    let node = temp.path().join("installs/node/1.0.0");
    let bin = if cfg!(windows) {
        node
    } else {
        node.join("bin")
    };
    std::fs::create_dir_all(&bin).unwrap();
    // Command lookup must use a command Node actually owns. An arbitrary
    // executable placed next to node is legacy global state, not Node itself.
    let executable = bin.join(format!("corepack{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&executable, b"owned command; must never execute").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let by_command = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "upgrade", "-g", "corepack"],
    );
    assert!(
        by_command.status.success(),
        "{}",
        String::from_utf8_lossy(&by_command.stderr)
    );
    std::fs::copy(
        &executable,
        bin.join(format!("fixture-node{}", std::env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    let third_party = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "upgrade", "-g", "fixture-node"],
    );
    assert!(!third_party.status.success());
    assert!(String::from_utf8_lossy(&third_party.stderr).contains("not selected globally"));
    assert_eq!(std::fs::read_to_string(&user_config).unwrap(), config);
    assert_eq!(
        std::fs::read_to_string(project.join("osdk.lock")).unwrap(),
        "project lock stays untouched"
    );
    let lock: toml::Value =
        toml::from_str(&std::fs::read_to_string(temp.path().join("config/osdk.lock")).unwrap())
            .unwrap();
    assert_eq!(
        lock["platforms"][platform_key()]["tools"],
        after["platforms"][platform_key()]["tools"]
    );
}

#[test]
fn global_upgrade_help_and_option_conflicts_are_explicit() {
    let temp = tempfile::tempdir().unwrap();
    for (lang, expected, commands) in [
        ("en", "user-global", "unique managed commands"),
        ("zh", "全局约束", "归属唯一的受管命令"),
    ] {
        let output = run_isolated(temp.path(), &["--lang", lang, "upgrade", "--help"]);
        assert!(output.status.success());
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(
            help.contains("--global") && help.contains(expected) && help.contains(commands),
            "{help}"
        );
    }
    let output = run_isolated(temp.path(), &["upgrade", "-g", "node", "-o", "foo=bar"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
}

#[cfg(unix)]
#[test]
fn global_upgrade_does_not_resolve_or_execute_unmanaged_path_commands() {
    let temp = tempfile::tempdir().unwrap();
    let external = temp.path().join("external");
    let marker = temp.path().join("was-executed");
    write_executable(
        &external.join("aad"),
        &format!("#!/bin/sh\n: > '{}'\n", marker.display()),
    );
    let probe = Command::new(external.join("aad"))
        .env_clear()
        .env("PATH", &external)
        .status()
        .unwrap();
    assert!(
        probe.success() && marker.exists(),
        "the external-command probe must be observable"
    );
    std::fs::remove_file(&marker).unwrap();
    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["--offline", "upgrade", "-g", "aad"],
        &[("PATH", external.to_str().unwrap())],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not selected globally"));
    assert!(!marker.exists());
    assert!(!temp.path().join("config/osdk.lock").exists());
}

#[test]
fn global_upgrade_requires_a_global_selection_and_keeps_constraints_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "[tools]\nnode = \"20\"\n").unwrap();
    for (operand, expected) in [
        ("go", "not selected globally"),
        ("node@latest", "osdk use -g"),
    ] {
        let output = run_isolated(temp.path(), &["--offline", "upgrade", "-g", operand]);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(!temp.path().join("config/osdk.lock").exists());
    assert!(!temp.path().join("osdk.lock").exists());
}

#[test]
fn upgrade_updates_lock_for_an_already_installed_exact_version() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"1.0.0\"\n").unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "upgrade"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lockfile.contains("version = \"1.0.0\""));
}

#[test]
fn project_use_updates_config_and_lock_for_an_already_installed_tool() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "use", "node@1.0.0"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = std::fs::read_to_string(project.join("osdk.toml")).unwrap();
    assert!(config.contains("node = \"1.0.0\""), "{config}");
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lockfile.contains(&format!("[platforms.{}.tools.node]", platform_key())));
    assert!(lockfile.contains("request = \"1.0.0\""), "{lockfile}");
    assert!(lockfile.contains("version = \"1.0.0\""), "{lockfile}");
}

#[test]
fn project_use_can_update_a_platform_excluded_tool_without_installing_it() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let excluded_os = if cfg!(windows) { "linux" } else { "windows" };
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[tools]\n\"conda:nasm\" = {{ version = \"2.16.3\", lazy = true, with = \"m2-diffutils\", when = {{ os = [\"{excluded_os}\"] }} }}\n"
        ),
    )
    .unwrap();

    let output = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "use", "conda:nasm@2.16"],
    );
    assert!(
        output.status.success(),
        "a version-only update must not try to install a tool excluded on this platform: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = std::fs::read_to_string(project.join("osdk.toml")).unwrap();
    let parsed: toml::Value = config.parse().unwrap();
    let tool = &parsed["tools"]["conda:nasm"];
    assert_eq!(tool["version"].as_str(), Some("2.16"));
    assert_eq!(tool["lazy"].as_bool(), Some(true));
    assert_eq!(tool["with"].as_str(), Some("m2-diffutils"));
    assert_eq!(tool["when"]["os"][0].as_str(), Some(excluded_os));
    assert!(
        !project.join("osdk.lock").exists(),
        "a platform-excluded declaration has no current-platform artifact to lock"
    );
    assert!(
        !temp.path().join("installs/conda_nasm").exists(),
        "the update must not bypass the platform filter and install the tool"
    );
}

#[test]
fn project_use_places_a_new_lock_beside_its_new_config() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("nested/project");
    std::fs::create_dir_all(&project).unwrap();
    let ancestor_lock = temp.path().join("osdk.lock");
    let ancestor_before = b"schema = 4\n";
    std::fs::write(&ancestor_lock, ancestor_before).unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "use", "node@1.0.0"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(project.join("osdk.toml").is_file());
    assert!(project.join("osdk.lock").is_file());
    assert_eq!(std::fs::read(ancestor_lock).unwrap(), ancestor_before);
}

#[test]
fn project_use_rolls_back_config_when_lock_update_fails() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config_path = project.join("osdk.toml");
    let config_before = b"[tools]\npython = \"3.14.7\"\n";
    std::fs::write(&config_path, config_before).unwrap();
    let lock_path = project.join("osdk.lock");
    let lock_before = b"this is not a lockfile\n";
    std::fs::write(&lock_path, lock_before).unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "use", "node@1.0.0"]);
    assert!(!output.status.success());
    assert_eq!(std::fs::read(&config_path).unwrap(), config_before);
    assert_eq!(std::fs::read(&lock_path).unwrap(), lock_before);
}

#[test]
fn bare_project_install_writes_lock_after_resolving_config() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"1.0.0\"\n").unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lockfile = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lockfile.contains(&format!("[platforms.{}.tools.node]", platform_key())));
    assert!(lockfile.contains("version = \"1.0.0\""), "{lockfile}");
}

#[test]
fn explicit_install_remains_one_shot_and_does_not_create_a_project_lock() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\n").unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "install", "node@1.0.0"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!project.join("osdk.lock").exists());
}

#[test]
fn install_without_arguments_consumes_matching_platform_lock() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"2.0.0\"\n").unwrap();
    let lock_path = project.join("osdk.lock");
    let lock_before = format!(
        "schema = 1\n\n[platforms.{}.tools.node]\nrequest = \"1.0.0\"\nversion = \"1.0.0\"\n",
        platform_key()
    );
    std::fs::write(&lock_path, &lock_before).unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!temp.path().join("installs/node/2.0.0").exists());
    assert_eq!(std::fs::read_to_string(lock_path).unwrap(), lock_before);
}

#[cfg(unix)]
#[test]
fn pypi_credentials_without_index_do_not_block_managed_install() {
    for credential in [
        "netrc",
        "NETRC",
        "PIP_KEYRING_PROVIDER",
        "UV_KEYRING_PROVIDER",
        "UV_INDEX_INTERNAL_USERNAME",
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::create_dir(root.join("home")).unwrap();
        std::fs::write(
            root.join("osdk.toml"),
            "[registries.python]\nurls = [\"https://127.0.0.1:1/simple/\"]\n",
        )
        .unwrap();
        let python = root.join("installs/python/3.12.0");
        write_executable(&python.join("bin/python3"), "#!/bin/sh\nexit 0\n");
        std::fs::write(python.join(".osdk-complete"), "").unwrap();
        let netrc = root.join("home/.netrc");
        std::fs::write(&netrc, "machine github.com login fixture\n").unwrap();
        let value = if credential == "NETRC" {
            netrc.to_str().unwrap()
        } else {
            "auto"
        };
        let mut env = if credential == "netrc" {
            vec![]
        } else {
            vec![(credential, value)]
        };
        env.push(("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()));
        let output = run_isolated_in_with_env(root, root, &["install", "pypi:fixture@1.2.3"], &env);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("no configured Python index is reachable"),
            "{credential}: {output:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn pypi_private_pip_index_serves_latest_and_reaches_installer() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("osdk.toml"), "").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let index = format!("http://{}/simple/", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut stream = accept_fixture_connection(&listener, "native Python index");
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let read = stream.read(&mut buf).unwrap();
            assert!(read > 0);
            request.extend_from_slice(&buf[..read]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(
            request.starts_with("GET /simple/private-fixture/ "),
            "{request}"
        );
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        let body = r#"<a href="private_fixture-9.8.7-py3-none-any.whl">private_fixture-9.8.7-py3-none-any.whl</a>"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });

    // A closed osdk-managed index would make this fail if the native one
    // were treated as a hint rather than used for both steps.
    std::fs::create_dir(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[registries.python]\nurls = [\"https://127.0.0.1:1/simple/\"]\n",
    )
    .unwrap();
    let pip_config = root.join("native-pip.conf");
    std::fs::write(&pip_config, format!("[install]\nindex-url = {index}\n")).unwrap();
    let python = root.join("installs/python/3.12.0");
    write_executable(
        &python.join("bin/python3"),
        r#"#!/bin/sh
[ "$1 $2" = "-m venv" ] || exit 10
/bin/mkdir -p "$3/bin"
/bin/cat > "$3/bin/python" <<'EOF'
#!/bin/sh
[ "$PIP_INDEX_URL" = "$FIXTURE_INDEX" ] || exit 11
[ "$PIP_CONFIG_FILE" = "$FIXTURE_PIP_CONFIG" ] || exit 12
[ "$*" = "-m pip install --only-binary=:all: private-fixture==9.8.7" ] || exit 13
/bin/cp "$0" "${0%/*}/private-fixture"
EOF
/bin/chmod +x "$3/bin/python"
"#,
    );
    std::fs::write(python.join(".osdk-complete"), "").unwrap();
    let pip_path = pip_config.to_str().unwrap();
    let output = run_isolated_in_with_env(
        root,
        root,
        &["install", "pypi:private-fixture"],
        &[
            ("PIP_CONFIG_FILE", pip_path),
            ("FIXTURE_PIP_CONFIG", pip_path),
            ("FIXTURE_INDEX", &index),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    assert!(root.join("installs/pypi/private-fixture/9.8.7").is_dir());
}

#[cfg(unix)]
#[test]
fn public_go_lookup_with_only_privacy_needs_no_runtime() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::fs::write(root.join("osdk.toml"), format!("[sources]\nselection = \"ordered\"\n[[sources.\"go:example.com/tool\".custom]]\nid = \"fixture\"\nkind = \"custom\"\ndownload_url = {endpoint:?}\n")).unwrap();
    let server = std::thread::spawn(move || {
        let mut stream = accept_fixture_connection(&listener, "public Go module");
        let mut request = [0; 2048];
        let n = stream.read(&mut request).unwrap();
        assert!(
            String::from_utf8_lossy(&request[..n]).starts_with("GET /example.com/tool/@v/list ")
        );
        let body = "v1.2.3\n";
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let output = run_isolated_in_with_env(
        root,
        root,
        &["list-remote", "go:example.com/tool"],
        &[
            ("GOPRIVATE", "private.example"),
            ("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()),
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "1.2.3");
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn env_exports_identify_managed_go_proxy_for_nested_lookup() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("osdk.toml"), "[tools]\ngo = \"1.24.0\"\n").unwrap();
    let runtime = root.join("installs/go/1.24.0");
    write_executable(
        &runtime.join("bin/go"),
        "#!/bin/sh\nprintf '%s' \"${OSDK_APPLIED_GOPROXY:-missing}\"\n",
    );
    complete_go_fixture(&runtime);
    let script = root.join("go-proxy.bash");
    std::fs::write(
        &script,
        r#"set -eu
eval "$("$OSDK_TEST_BIN" env --format bash)"
[ "$OSDK_APPLIED_GOPROXY" = "$GOPROXY" ]
[ "$("$OSDK_TEST_BIN" exec -- go env GOPROXY)" = "$GOPROXY" ]
"#,
    )
    .unwrap();
    let mut command = isolated_command(root, root, Path::new("/bin/bash"));
    command
        .args(["--noprofile", "--norc"])
        .arg(&script)
        .env("OSDK_TEST_BIN", osdk());
    let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
    assert!(output.status.success(), "{output:?}");
}

#[cfg(unix)]
#[test]
fn first_hook_after_env_or_exec_keeps_go_proxy_origin_and_restores_absence() {
    for entry in ["env", "exec"] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        std::fs::write(root.join("osdk.toml"), format!("[tools]\ngo=\"1.24.0\"\n[sources]\nselection=\"ordered\"\n[[sources.\"go:example.com/tool\".custom]]\nid=\"fixture\"\nkind=\"custom\"\ndownload_url={endpoint:?}\n")).unwrap();
        let runtime = root.join("installs/go/1.24.0");
        write_executable(&runtime.join("bin/go"), "#!/bin/sh\nexit 42\n");
        complete_go_fixture(&runtime);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let mut stream = accept_fixture_connection(&listener, "first hook Go proxy");
                let mut buf = [0; 2048];
                let n = stream.read(&mut buf).unwrap();
                let request = String::from_utf8_lossy(&buf[..n]);
                let body = if request.starts_with("GET /example.com/tool/@v/list ") {
                    "v1.2.3\n"
                } else {
                    assert!(
                        request.starts_with("GET /example.com/tool/@v/v1.2.3.info "),
                        "{request}"
                    );
                    r#"{"Version":"v1.2.3","Time":"2026-01-01T00:00:00Z"}"#
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let script = r#"set -eu
if [ "$ENTRY" = env ]; then eval "$("$OSDK_TEST_BIN" env --format bash)"; fi
[ -z "${OSDK_ORIG_GOPROXY_SET+x}" ]
[ "$GOPROXY" = "$OSDK_APPLIED_GOPROXY" ]
eval "$("$OSDK_TEST_BIN" hook-env --shell bash)"
[ "$OSDK_ORIG_GOPROXY_PRESENT" = 0 ]
[ "$("$OSDK_TEST_BIN" list-remote go:example.com/tool)" = 1.2.3 ]
"$OSDK_TEST_BIN" lock go:example.com/tool@1.2.3
eval "$("$OSDK_TEST_BIN" hook-env --shell bash)"
eval "$("$OSDK_TEST_BIN" deactivate bash)"
[ -z "${GOPROXY+x}" ] && [ -z "${OSDK_APPLIED_GOPROXY+x}" ]
[ -z "${OSDK_ORIG_GOPROXY_SET+x}" ]
# A user override before the first hook remains the user's value.
eval "$("$OSDK_TEST_BIN" env --format bash)"
export GOPROXY=http://127.0.0.1:1,user
_hook=$("$OSDK_TEST_BIN" hook-env --shell bash)
eval "$_hook"
[ "$GOPROXY" = http://127.0.0.1:1,user ]
eval "$("$OSDK_TEST_BIN" deactivate bash)"
[ "$GOPROXY" = http://127.0.0.1:1,user ]
unset GOPROXY
# A later override or unset must not be restored from an old snapshot.
eval "$("$OSDK_TEST_BIN" env --format bash)"
eval "$("$OSDK_TEST_BIN" hook-env --shell bash)"
export GOPROXY=off
eval "$("$OSDK_TEST_BIN" deactivate bash)"
[ "$GOPROXY" = off ]
unset GOPROXY
eval "$("$OSDK_TEST_BIN" env --format bash)"
eval "$("$OSDK_TEST_BIN" hook-env --shell bash)"
unset GOPROXY
eval "$("$OSDK_TEST_BIN" deactivate bash)"
[ -z "${GOPROXY+x}" ]
"#;
        let path = root.join("go-proxy.bash");
        std::fs::write(&path, script).unwrap();
        let mut command = if entry == "exec" {
            let mut command = isolated_command(root, root, &osdk());
            command.args(["exec", "--", "/bin/bash"]);
            command
        } else {
            isolated_command(root, root, Path::new("/bin/bash"))
        };
        command
            .args(["--noprofile", "--norc"])
            .arg(&path)
            .env("ENTRY", entry)
            .env("OSDK_TEST_BIN", osdk())
            .env("GOENV", "off")
            .env("OSDK_TRUSTED_CONFIG_PATHS", root);
        let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
        assert!(output.status.success(), "{entry}: {output:?}");
        server.join().unwrap();
        let lock = std::fs::read_to_string(root.join("osdk.lock")).unwrap();
        assert!(lock.contains(&format!("source = {endpoint:?}")), "{lock}");
    }
}

#[cfg(unix)]
#[test]
fn fish_go_proxy_env_and_exec_survive_first_hook_and_deactivation() {
    let fish = std::env::var_os("OSDK_TEST_FISH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|directory| directory.join("fish"))
                .find(|candidate| candidate.is_file())
        });
    let Some(fish) = fish else {
        eprintln!("skipping Fish CLI regression: interpreter unavailable");
        return;
    };
    for entry in ["env", "exec"] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::write(root.join("osdk.toml"), "[tools]\ngo=\"1.24.0\"\n").unwrap();
        let runtime = root.join("installs/go/1.24.0");
        write_executable(&runtime.join("bin/go"), "#!/bin/sh\nexit 42\n");
        complete_go_fixture(&runtime);
        let script = r#"
function apply
    set -l text ($OSDK_TEST_BIN $argv | string collect)
    test $pipestatus[1] = 0; or exit 81
    test -n "$text"; or exit 82
    eval $text
end
if test $ENTRY = env
    apply env --format fish
end
not set -q OSDK_ORIG_GOPROXY_SET; or exit 83
test "$GOPROXY" = "$OSDK_APPLIED_GOPROXY"; or exit 84
set -l managed "$GOPROXY"
apply hook-env --shell fish
test "$OSDK_ORIG_GOPROXY_PRESENT" = 0; or exit 85
apply hook-env --shell fish
test "$OSDK_ORIG_GOPROXY_PRESENT" = 0; or exit 85
test "$GOPROXY" = "$managed"; or exit 86
apply deactivate fish
not set -q GOPROXY; or exit 87
not set -q OSDK_APPLIED_GOPROXY; or exit 88
apply env --format fish
set -gx GOPROXY https://user.example,direct
apply hook-env --shell fish
apply deactivate fish
test "$GOPROXY" = https://user.example,direct; or exit 89
set -e GOPROXY
apply env --format fish
apply hook-env --shell fish
set -gx GOPROXY off
apply deactivate fish
test "$GOPROXY" = off; or exit 90
set -e GOPROXY
apply env --format fish
apply hook-env --shell fish
set -e GOPROXY
apply deactivate fish
not set -q GOPROXY; or exit 91
echo FISH_GO_PROXY_OK
"#;
        let path = root.join("go-proxy.fish");
        std::fs::write(&path, script).unwrap();
        let mut command = if entry == "exec" {
            let mut command = isolated_command(root, root, &osdk());
            command.args(["exec", "--"]).arg(&fish);
            command
        } else {
            isolated_command(root, root, &fish)
        };
        command
            .arg("--no-config")
            .arg(&path)
            .env("ENTRY", entry)
            .env("OSDK_TEST_BIN", osdk())
            .env("GOENV", "off")
            .env("OSDK_TRUSTED_CONFIG_PATHS", root);
        let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
        assert!(output.status.success(), "Fish {entry}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("FISH_GO_PROXY_OK"),
            "{output:?}"
        );
        eprintln!("Fish CLI {entry} first/repeated hook and restoration executed on Linux/Unix");
    }
}

#[cfg(unix)]
#[test]
fn osdk_precedence_bypasses_native_go_and_python_sources() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("osdk.toml"), "[settings.precedence]\ngo = \"osdk\"\npython = \"osdk\"\n[registries.python]\nurls = [\"https://127.0.0.1:1/simple/\"]\n[sources]\nselection = \"ordered\"\n[[sources.\"go:example.com/tool\".custom]]\nid = \"fixture\"\nkind = \"custom\"\ndownload_url = \"http://127.0.0.1:1\"\n").unwrap();
    let env = [
        ("GOPROXY", "off"),
        (
            "PIP_INDEX_URL",
            "https://user:secret@private.example/simple",
        ),
        ("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()),
    ];
    for tool in ["go:example.com/tool", "pypi:fixture"] {
        let output = run_isolated_in_with_env(root, root, &["list-remote", tool], &env);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(!error.contains("requires a managed Go runtime"), "{error}");
        assert!(!error.contains("without credentials"), "{error}");
        assert!(
            error.contains("127.0.0.1:1") || error.contains("no configured Python index"),
            "{error}"
        );
    }
}

#[cfg(unix)]
#[test]
fn activated_go_honors_command_proxy_and_off_in_lookup_and_execution() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("osdk.toml"), "[tools]\ngo = \"1.24.0\"\n").unwrap();
    let runtime = root.join("installs/go/1.24.0");
    let chain = "http://127.0.0.1:1/proxy/,off";
    write_executable(
        &runtime.join("bin/go"),
        &r#"#!/bin/sh
set -eu
case "$1" in
    env) printf '%s\n' "${GOPROXY:-}" ;;
    list)
        case "${GOPROXY:-}" in
            'FIXTURE_CHAIN') version=v1.2.3 ;;
            off) printf 'module lookup disabled by GOPROXY=off\n' >&2; exit 1 ;;
            *) version=v9.0.0 ;;
        esac
        printf '{"Path":"example.com/acme/tool","Version":"%s","Versions":["%s"]}\n' "$version" "$version"
        ;;
    *) exit 2 ;;
esac
"#
        .replace("FIXTURE_CHAIN", chain),
    );
    complete_go_fixture(&runtime);

    let script = root.join("go-proxy.bash");
    std::fs::write(
        &script,
        r#"
set -eu
eval "$("$OSDK_TEST_BIN" activate bash)"
case "$GOPROXY" in https://*'|direct') ;; *) exit 10 ;; esac
[[ "$("$OSDK_TEST_BIN" exec -- go env GOPROXY)" == "$GOPROXY" ]]
(
    eval "$("$OSDK_TEST_BIN" deactivate bash)"
    [[ -z "${GOPROXY+x}" && -z "${OSDK_APPLIED_GOPROXY+x}" ]]
)
# An unmodified activation value must defer to a Go env file added later.
printf 'GOPROXY=off\n' > "$GOENV"
tool=go:example.com/acme/tool
result=$(GOPROXY="$FIXTURE_CHAIN" "$OSDK_TEST_BIN" list-remote "$tool")
[[ "$result" == 1.2.3 ]]
if result=$(GOPROXY=off "$OSDK_TEST_BIN" list-remote "$tool" 2>&1); then exit 11; fi
[[ "$result" == *'module lookup disabled by GOPROXY=off'* ]]
[[ "$(GOPROXY=off "$OSDK_TEST_BIN" exec -- go env GOPROXY)" == off ]]
[[ "$(GOPROXY="$FIXTURE_CHAIN" "$OSDK_TEST_BIN" exec -- go env GOPROXY)" == "$FIXTURE_CHAIN" ]]
[[ -z "$("$OSDK_TEST_BIN" exec -- go env GOPROXY)" ]]
export GOPROXY="$FIXTURE_CHAIN"
(
    eval "$("$OSDK_TEST_BIN" deactivate bash)"
    [[ "$GOPROXY" == "$FIXTURE_CHAIN" && -z "${OSDK_APPLIED_GOPROXY+x}" ]]
)
_osdk_hook
[[ "$GOPROXY" == "$FIXTURE_CHAIN" && -z "${OSDK_APPLIED_GOPROXY+x}" ]]
"#,
    )
    .unwrap();
    let bash = std::env::var_os("OSDK_TEST_BASH").unwrap_or_else(|| "/bin/bash".into());
    let mut command = isolated_command(root, root, Path::new(&bash));
    command
        .args(["--noprofile", "--norc"])
        .arg(&script)
        .env("GOENV", root.join("go.env"))
        .env("OSDK_TEST_BIN", osdk())
        .env("FIXTURE_CHAIN", chain);
    let output = run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT);
    assert!(
        output.status.success(),
        "status={}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn complete_go_fixture(runtime: &Path) {
    write_executable(&runtime.join("bin/gofmt"), "#!/bin/sh\nexit 0\n");
    write_executable(&runtime.join("pkg/tool/compile"), "#!/bin/sh\nexit 0\n");
    std::fs::create_dir_all(runtime.join("src/runtime")).unwrap();
    std::fs::write(runtime.join("src/runtime/runtime.go"), "package runtime\n").unwrap();
    std::fs::write(runtime.join("VERSION"), "go1.24.0\n").unwrap();
    std::fs::write(runtime.join("go.env"), "GOTOOLCHAIN=local\n").unwrap();
    std::fs::write(runtime.join(".osdk-complete"), "").unwrap();
}

#[cfg(unix)]
#[test]
fn private_go_lookup_never_retries_a_public_parent() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let runtime = root.join("installs/go/1.24.0");
    write_executable(
        &runtime.join("bin/go"),
        r#"#!/bin/sh
[ "$1 $2 $3 $4" = "list -m -json -versions" ] || exit 2
case "$5" in
    private.example/acme/secret/fail/* | private.example/acme/secret/fail | private.example/acme/secret/found/cli)
        printf 'private module unavailable\n' >&2; exit 1 ;;
    private.example/acme/secret/empty/* | private.example/acme/secret/empty | private.example/acme/secret)
        printf '{"Path":"%s","Versions":[]}\n' "$5" ;;
    private.example/acme/secret/found)
        printf '{"Path":"%s","Versions":["v1.2.3"]}\n' "$5" ;;
    private.example/acme)
        printf '{"Path":"%s","Versions":["v9.0.0"]}\n' "$5" ;;
    *) exit 2 ;;
esac
"#,
    );
    complete_go_fixture(&runtime);
    let lookup = |package, privacy, no_proxy| {
        run_isolated_in_with_env(
            root,
            root,
            &[
                "list-remote",
                &format!("go:private.example/acme/secret/{package}/cli"),
            ],
            &[
                ("GOPROXY", "http://127.0.0.1:1|off"),
                ("GOPRIVATE", privacy),
                ("GONOPROXY", no_proxy),
            ],
        )
    };
    let privacy = "*.example/acme/secret/";
    for (pattern, no_proxy) in [("unrelated.example", ""), (privacy, "none")] {
        let public = lookup("fail", pattern, no_proxy);
        assert!(public.status.success(), "{public:?}");
        assert_eq!(String::from_utf8_lossy(&public.stdout).trim(), "9.0.0");
    }
    let found = lookup("found", privacy, "");
    assert!(found.status.success(), "{found:?}");
    assert_eq!(String::from_utf8_lossy(&found.stdout).trim(), "1.2.3");
    for (package, reason) in [
        ("fail", "private module unavailable"),
        ("empty", "no module versions found"),
    ] {
        let private = lookup(package, privacy, "");
        let error = String::from_utf8_lossy(&private.stderr);
        assert!(!private.status.success(), "{private:?}");
        assert!(error.contains(reason), "{error}");
        assert!(
            error.contains(
                "search limited to private module paths under `private.example/acme/secret`"
            ),
            "{error}"
        );
    }
}

#[cfg(unix)]
#[test]
fn go_native_file_policy_reaches_version_lookup_install_and_shim() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::write(root.join("osdk.toml"), "[tools]\ngo = \"1.24.0\"\n").unwrap();
    let goenv = root.join("go.env");
    let chain = "http://127.0.0.1:1/,https://private.example/proxy|direct";
    std::fs::write(
        &goenv,
        format!("GOPROXY={chain}\nGOPRIVATE=private.example\n"),
    )
    .unwrap();
    let runtime = root.join("installs/go/1.24.0");
    let provider_calls = root.join("go-provider-calls");
    let script = format!(
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{}'
if [ "$1" = "env" ]; then
    [ -z "${{GOPROXY:-}}" ] || exit 10
    [ "$GOENV" = '{}' ] || exit 11
    printf 'native go env retained\n'
    exit
fi
[ "$GOPROXY" = '{chain}' ] || exit 12
[ "$GOPRIVATE" = 'private.example' ] || exit 13
[ "${{GONOPROXY-unset}}" = unset ] || exit 14
[ "$GOENV" = off ] && [ "$GOAUTH" = off ] || exit 15
case "$*" in
    'list -m -json private.example/acme/cli/cmd/cli@latest') exit 1 ;;
    'list -m -json private.example/acme/cli/cmd@latest') exit 1 ;;
    'list -m -json private.example/acme/cli@latest')
        printf '%s\n' '{{"Path":"private.example/acme/cli","Version":"v1.2.3"}}' ;;
    'install private.example/acme/cli/cmd/cli@v1.2.3')
        /bin/mkdir -p "$GOBIN"
        printf '#!/bin/sh\nprintf native-cli-ok\n' > "$GOBIN/cli"
        /bin/chmod +x "$GOBIN/cli" ;;
    *) exit 16 ;;
esac
"#,
        provider_calls.display(),
        goenv.display()
    );
    write_executable(&runtime.join("bin/go"), &script);
    complete_go_fixture(&runtime);

    let env = [
        ("GOENV", goenv.to_str().unwrap()),
        // The public proxy left by a prior activation must not replace GOENV.
        ("GOPROXY", "https://proxy.golang.org|direct"),
        ("OSDK_APPLIED_GOPROXY", "https://proxy.golang.org|direct"),
        ("OSDK_MANAGED_ENV", "GOPROXY"),
        ("OSDK_ORIG_GOPROXY_SET", "1"),
        ("OSDK_ORIG_GOPROXY_PRESENT", "0"),
        ("OSDK_TRUSTED_CONFIG_PATHS", root.to_str().unwrap()),
    ];
    let output = run_isolated_in_with_env(
        root,
        root,
        &["use", "go:private.example/acme/cli/cmd/cli@latest"],
        &env,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lock = std::fs::read_to_string(root.join("osdk.lock")).unwrap();
    assert!(lock.contains("version = \"1.2.3\""), "{lock}");
    assert!(lock.contains("source = \"native\""), "{lock}");
    assert!(
        lock.contains("module = \"private.example/acme/cli\""),
        "{lock}"
    );
    assert!(!lock.contains(chain), "{lock}");

    let shim_env =
        run_isolated_in_with_env(root, root, &["exec", "--", "go", "env", "GOPROXY"], &env);
    assert!(
        shim_env.status.success(),
        "{}",
        String::from_utf8_lossy(&shim_env.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&shim_env.stdout).trim(),
        "native go env retained"
    );

    let calls_before_replay = std::fs::read_to_string(&provider_calls).unwrap();
    let replay = |args: &[&str]| run_isolated_in_with_env(root, root, args, &env);
    let original_policy = replay(&["install"]);
    assert!(original_policy.status.success(), "{original_policy:?}");
    let original_goenv = std::fs::read_to_string(&goenv).unwrap();
    std::fs::write(&goenv, "GOPROXY=off\nGOPRIVATE=private.example\n").unwrap();
    let changed_policy = replay(&["install"]);
    assert!(changed_policy.status.success(), "{changed_policy:?}");
    let offline_reuse = replay(&["--offline", "install"]);
    assert!(offline_reuse.status.success(), "{offline_reuse:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("osdk.lock")).unwrap(),
        lock
    );
    assert_eq!(
        std::fs::read_to_string(&provider_calls).unwrap(),
        calls_before_replay
    );
    std::fs::write(&goenv, original_goenv).unwrap();

    let removed = run_isolated_in_with_env(
        root,
        root,
        &[
            "--yes",
            "uninstall",
            "go:private.example/acme/cli/cmd/cli@1.2.3",
        ],
        &env,
    );
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    // A changed policy reaches the provider; it is not rejected by lock identity.
    let mut override_env = env.to_vec();
    override_env.push(("GOPROXY", "off"));
    let replay = run_isolated_in_with_env(root, root, &["install"], &override_env);
    assert!(!replay.status.success());
    assert!(std::fs::read_to_string(&provider_calls)
        .unwrap()
        .ends_with("install private.example/acme/cli/cmd/cli@v1.2.3\n"));
}

#[cfg(unix)]
#[test]
fn go_tool_use_publishes_locks_reuses_offline_and_uninstalls_exact_identity() {
    go_tool_use_fixture(GoToolReuse::Unpinned);
}

#[cfg(unix)]
#[test]
fn pinned_go_tool_reuses_install_without_resolving_again() {
    go_tool_use_fixture(GoToolReuse::Pinned { latest: false });
}

#[cfg(unix)]
#[test]
fn pinned_go_tool_reuses_latest_offline_without_metadata_cache() {
    go_tool_use_fixture(GoToolReuse::Pinned { latest: true });
}

#[cfg(unix)]
#[test]
fn pinned_go_latest_skips_a_higher_version_built_with_another_runtime() {
    go_tool_use_fixture(GoToolReuse::MixedRuntime);
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum GoToolReuse {
    Unpinned,
    MixedRuntime,
    Pinned { latest: bool },
    Locked { offline: bool, other_proxy: bool },
}

#[cfg(unix)]
#[test]
fn locked_go_tool_installs_from_bound_proxy_instead_of_reusing_another_source() {
    go_tool_use_fixture(GoToolReuse::Locked {
        offline: false,
        other_proxy: true,
    });
}

#[cfg(unix)]
#[test]
fn locked_go_tool_rejects_other_proxy_offline() {
    go_tool_use_fixture(GoToolReuse::Locked {
        offline: true,
        other_proxy: true,
    });
}

#[cfg(unix)]
#[test]
fn locked_go_tool_installs_bound_module_instead_of_reusing_another_module() {
    go_tool_use_fixture(GoToolReuse::Locked {
        offline: false,
        other_proxy: false,
    });
}

#[cfg(unix)]
#[test]
fn locked_go_tool_rejects_other_module_offline() {
    go_tool_use_fixture(GoToolReuse::Locked {
        offline: true,
        other_proxy: false,
    });
}

#[cfg(unix)]
fn go_tool_use_fixture(scenario: GoToolReuse) {
    let initial_version = if matches!(scenario, GoToolReuse::MixedRuntime) {
        "1.9.0"
    } else {
        "1.2.3"
    };
    let initial_tool = format!("go:example.com/acme/tool/cmd/tool@{initial_version}");
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let versions = if matches!(scenario, GoToolReuse::MixedRuntime) {
            vec![initial_version, "1.10.0", "2.0.0"]
        } else {
            vec![initial_version]
        };
        for request_number in 0..versions.len() * 3 {
            let version = versions[request_number / 3];
            let mut stream = accept_fixture_connection(&listener, "Go proxy fixture server");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let request = String::from_utf8(request).unwrap();
            let module = match request_number % 3 {
                0 => "example.com/acme/tool/cmd/tool",
                1 => "example.com/acme/tool/cmd",
                _ => "example.com/acme/tool",
            };
            let expected = format!("/{module}/@v/v{version}.info");
            assert!(
                request.starts_with(&format!("GET {expected} ")),
                "{request}"
            );
            if request_number % 3 < 2 {
                stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            } else {
                let body = format!(r#"{{"Version":"v{version}","Time":"2026-01-01T00:00:00Z"}}"#);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        }
    });

    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        format!(
            r#"[sources]
selection = "ordered"

[tools]
go = "1.24.0"

[[sources."go:example.com/acme/tool/cmd/tool".custom]]
id = "fixture"
kind = "custom"
download_url = {endpoint:?}
"#
        ),
    )
    .unwrap();

    let runtime = temporary.path().join("installs/go/1.24.0");
    let calls = temporary.path().join("go-provider.log");
    let runtime_versions = if matches!(scenario, GoToolReuse::MixedRuntime) {
        vec!["1.24.0", "1.25.0"]
    } else {
        vec!["1.24.0"]
    };
    for runtime_version in runtime_versions {
        let runtime = temporary.path().join("installs/go").join(runtime_version);
        std::fs::create_dir_all(runtime.join("pkg/tool")).unwrap();
        std::fs::create_dir_all(runtime.join("src/runtime")).unwrap();
        write_executable(
        &runtime.join("bin/go"),
        &format!(
            "#!/bin/sh\nset -eu\nmkdir -p \"$GOBIN\"\nprintf '#!/bin/sh\nprintf go-tool-ok\\n\n' > \"$GOBIN/tool\"\nchmod +x \"$GOBIN/tool\"\nprintf '%s|%s|%s|%s|%s\\n' \"$*\" \"$GOROOT\" \"$GOPROXY\" \"$GOTOOLCHAIN\" \"$CGO_ENABLED\" >> '{}'\n",
            calls.display()
        ),
    );
        write_executable(&runtime.join("bin/gofmt"), "#!/bin/sh\nexit 0\n");
        write_executable(&runtime.join("pkg/tool/compile"), "#!/bin/sh\nexit 0\n");
        std::fs::write(runtime.join("src/runtime/runtime.go"), "package runtime\n").unwrap();
        std::fs::write(runtime.join("VERSION"), format!("go{runtime_version}\n")).unwrap();
        std::fs::write(runtime.join("go.env"), "GOTOOLCHAIN=local\n").unwrap();
        std::fs::write(runtime.join(".osdk-complete"), b"").unwrap();
    }

    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["use", &initial_tool],
        &[
            ("PATH", "/usr/bin:/bin"),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
        ],
    );
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if matches!(scenario, GoToolReuse::MixedRuntime) {
        for (tool_version, runtime_version) in [("1.10.0", "1.24.0"), ("2.0.0", "1.25.0")] {
            let higher = run_isolated_in_with_env(
                temporary.path(),
                &project,
                &[
                    "install",
                    &format!("go@{runtime_version}"),
                    &format!("go:example.com/acme/tool/cmd/tool@{tool_version}"),
                ],
                &[
                    ("PATH", "/usr/bin:/bin"),
                    ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
                ],
            );
            assert!(
                higher.status.success(),
                "stdout={}\nstderr={}",
                String::from_utf8_lossy(&higher.stdout),
                String::from_utf8_lossy(&higher.stderr)
            );
        }
        let report = osdk_core::inventory::scan_installs_for_tool(
            &temporary.path().join("installs"),
            "go:example.com/acme/tool/cmd/tool",
            &osdk_core::inventory::ScanOptions::default(),
        )
        .unwrap();
        assert_eq!(report.installs.len(), 3);
        for (version, runtime) in [
            (initial_version, "1.24.0"),
            ("1.10.0", "1.24.0"),
            ("2.0.0", "1.25.0"),
        ] {
            let identity = &report
                .installs
                .iter()
                .find(|install| install.manifest.identity.version == version)
                .unwrap()
                .manifest
                .identity;
            assert_eq!(identity.materials.get("proxy"), Some(&endpoint));
            assert!(identity
                .dependencies
                .iter()
                .any(|dependency| dependency.id == "go" && dependency.version == runtime));
        }
    }
    server.join().unwrap();

    let config = std::fs::read_to_string(project.join("osdk.toml")).unwrap();
    assert!(config.contains(&format!(
        "\"go:example.com/acme/tool/cmd/tool\" = {initial_version:?}"
    )));
    let lock = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    for expected in [
        "schema = 4",
        "runtime = \"go\"",
        "runtime_version = \"1.24.0\"",
        "source = \"http://127.0.0.1:",
        "module = \"example.com/acme/tool\"",
    ] {
        assert!(lock.contains(expected), "missing {expected}: {lock}");
    }
    let provider_calls = std::fs::read_to_string(&calls).unwrap();
    assert!(provider_calls.contains(&format!(
        "install example.com/acme/tool/cmd/tool@v{initial_version}|{}|{}|local|0",
        runtime.display(),
        endpoint
    )));

    if matches!(
        scenario,
        GoToolReuse::Pinned { .. } | GoToolReuse::MixedRuntime
    ) {
        let latest = !matches!(scenario, GoToolReuse::Pinned { latest: false });
        let pin = run_isolated_in_with_env(
            temporary.path(),
            &project,
            &[
                "source",
                "pin",
                "go:example.com/acme/tool/cmd/tool",
                "fixture",
            ],
            &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
        );
        assert!(
            pin.status.success(),
            "{}",
            String::from_utf8_lossy(&pin.stderr)
        );
        // The proxy has stopped and all metadata is gone. A successful reuse
        // must come from the published install, not cached version resolution.
        std::fs::remove_dir_all(temporary.path().join("cache")).unwrap();
        let args = if latest {
            vec![
                "--offline",
                "install",
                "go:example.com/acme/tool/cmd/tool@latest",
            ]
        } else {
            vec!["install", &initial_tool]
        };
        let reused = run_isolated_in_with_env(
            temporary.path(),
            &project,
            &args,
            &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
        );
        assert!(
            reused.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&reused.stdout),
            String::from_utf8_lossy(&reused.stderr)
        );
        let stdout = String::from_utf8_lossy(&reused.stdout);
        assert!(
            stdout.contains(if matches!(scenario, GoToolReuse::MixedRuntime) {
                "go:example.com/acme/tool/cmd/tool@1.10.0"
            } else {
                &initial_tool
            }) && stdout.contains("already installed"),
            "{stdout}"
        );
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), provider_calls);
        if matches!(scenario, GoToolReuse::MixedRuntime) {
            assert_eq!(provider_calls.lines().count(), 3, "{provider_calls}");
            let replay = run_isolated_in_with_env(
                temporary.path(),
                &project,
                &["--offline", "install"],
                &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
            );
            assert!(
                replay.status.success(),
                "{}",
                String::from_utf8_lossy(&replay.stderr)
            );
            assert!(String::from_utf8_lossy(&replay.stdout).contains(&initial_tool));
            assert_eq!(
                std::fs::read_to_string(project.join("osdk.lock")).unwrap(),
                lock
            );
            let exact = run_isolated_in_with_env(
                temporary.path(),
                &project,
                &[
                    "--offline",
                    "install",
                    "go:example.com/acme/tool/cmd/tool@1.2.4",
                ],
                &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
            );
            assert!(
                !exact.status.success(),
                "an exact request must not reuse either installed version"
            );
            assert!(
                String::from_utf8_lossy(&exact.stderr)
                    .contains("offline Go install requires an already complete matching install"),
                "{}",
                String::from_utf8_lossy(&exact.stderr)
            );
            assert_eq!(std::fs::read_to_string(&calls).unwrap(), provider_calls);
        }

        std::fs::write(
            project.join("osdk.toml"),
            format!("{config}\n[tasks.verify]\nrun = [{{ argv = [\"tool\"] }}]\ntools = [\"go:example.com/acme/tool/cmd/tool\"]\n"),
        ).unwrap();
        for args in [
            vec!["--offline", "run", "verify"],
            vec!["--offline", "use", &initial_tool],
            vec![
                "--offline",
                "exec",
                "--tool",
                "go:example.com/acme/tool/cmd/tool@latest",
                "--",
                "tool",
            ],
        ] {
            let reused = run_isolated_in_with_env(
                temporary.path(),
                &project,
                &args,
                &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
            );
            assert!(
                reused.status.success(),
                "stdout={}\nstderr={}",
                String::from_utf8_lossy(&reused.stdout),
                String::from_utf8_lossy(&reused.stderr)
            );
            if args.contains(&"exec") || args.contains(&"run") {
                let stdout = String::from_utf8_lossy(&reused.stdout);
                assert!(stdout.contains("go-tool-ok"), "{stdout}");
                assert!(!stdout.contains("installing task tools"), "{stdout}");
            }
        }
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), provider_calls);

        let gofmt = runtime.join("bin/gofmt");
        let original = std::fs::read(&gofmt).unwrap();
        std::fs::write(&gofmt, "#!/bin/sh\nexit 1\n").unwrap();
        let changed_runtime = run_isolated_in_with_env(
            temporary.path(),
            &project,
            &[
                "--offline",
                "install",
                "go:example.com/acme/tool/cmd/tool@latest",
            ],
            &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
        );
        assert!(!changed_runtime.status.success());
        assert!(String::from_utf8_lossy(&changed_runtime.stderr)
            .contains("offline Go proxy metadata cache miss"));
        std::fs::write(&gofmt, original).unwrap();
    }

    if let GoToolReuse::Locked {
        offline,
        other_proxy,
    } = scenario
    {
        let locked_proxy = if other_proxy {
            format!("{endpoint}/locked")
        } else {
            endpoint.clone()
        };
        let locked_module = if other_proxy {
            "example.com/acme/tool"
        } else {
            "example.com/acme/tool/cmd"
        };
        let lock = lock
            .replace(
                &format!("source = {endpoint:?}"),
                &format!("source = {locked_proxy:?}"),
            )
            .replace(
                "module = \"example.com/acme/tool\"",
                &format!("module = {locked_module:?}"),
            );
        assert!(lock.contains(&format!("source = {locked_proxy:?}")));
        assert!(lock.contains(&format!("module = {locked_module:?}")));
        std::fs::write(project.join("osdk.lock"), &lock).unwrap();
        std::fs::remove_dir_all(temporary.path().join("cache")).unwrap();
        let args = if offline {
            vec!["--offline", "install"]
        } else {
            vec!["install"]
        };
        let replay = run_isolated_in_with_env(
            temporary.path(),
            &project,
            &args,
            &[
                ("PATH", "/usr/bin:/bin"),
                ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
            ],
        );
        let stdout = String::from_utf8_lossy(&replay.stdout);
        let stderr = String::from_utf8_lossy(&replay.stderr);
        assert!(
            !stdout
                .lines()
                .any(|line| line.starts_with("go:") && line.contains("already installed")),
            "{stdout}"
        );
        let report = osdk_core::inventory::scan_installs_for_tool(
            &temporary.path().join("installs"),
            "go:example.com/acme/tool/cmd/tool",
            &osdk_core::inventory::ScanOptions::default(),
        )
        .unwrap();
        if offline {
            assert!(!replay.status.success(), "stdout={stdout}\nstderr={stderr}");
            assert!(
                stderr.contains("offline Go install requires an already complete matching install"),
                "{stderr}"
            );
            assert_eq!(std::fs::read_to_string(&calls).unwrap(), provider_calls);
            assert_eq!(report.installs.len(), 1);
        } else {
            assert!(replay.status.success(), "stdout={stdout}\nstderr={stderr}");
            let calls = std::fs::read_to_string(&calls).unwrap();
            assert_eq!(calls.lines().count(), 2, "{calls}");
            assert!(
                calls
                    .lines()
                    .last()
                    .unwrap()
                    .contains(&format!("|{locked_proxy}|local|0")),
                "{calls}"
            );
            assert_eq!(report.installs.len(), 2);
            let installed = report
                .installs
                .iter()
                .find(|installed| {
                    installed.manifest.identity.materials.get("proxy") == Some(&locked_proxy)
                        && installed
                            .manifest
                            .identity
                            .materials
                            .get("module-root")
                            .map(String::as_str)
                            == Some(locked_module)
                })
                .expect("published install must retain both locked materials");
            assert!(installed.install_root.join("bin/tool").is_file());
            let resolution: serde_json::Value = serde_json::from_slice(
                &std::fs::read(installed.install_root.join("go-resolution.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(resolution["proxy"], locked_proxy);
            assert_eq!(resolution["module_root"], locked_module);
        }
        assert_eq!(
            std::fs::read_to_string(project.join("osdk.lock")).unwrap(),
            lock
        );
        return;
    }

    let offline = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["--offline", "install"],
        &[
            ("PATH", "/usr/bin:/bin"),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
        ],
    );
    assert!(
        offline.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&offline.stdout),
        String::from_utf8_lossy(&offline.stderr)
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), provider_calls);

    let location = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["where", &initial_tool],
        &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
    );
    assert!(
        location.status.success(),
        "{}",
        String::from_utf8_lossy(&location.stderr)
    );
    let install_root = PathBuf::from(String::from_utf8(location.stdout).unwrap().trim());
    assert!(install_root.join("bin/tool").is_file());

    let uninstall = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["--yes", "uninstall", &initial_tool],
        &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
    );
    assert!(
        uninstall.status.success(),
        "{}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    assert!(!install_root.exists());
    for policy in ["GOPRIVATE", "GOPROXY"] {
        let value = if policy == "GOPROXY" {
            "http://127.0.0.1:1|direct"
        } else {
            "private.example"
        };
        let replay = run_isolated_in_with_env(
            temporary.path(),
            &project,
            &["install"],
            &[
                (policy, value),
                ("PATH", "/usr/bin:/bin"),
                ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
            ],
        );
        assert!(replay.status.success(), "{replay:?}");
        assert_eq!(
            std::fs::read_to_string(project.join("osdk.lock")).unwrap(),
            lock
        );
        let uninstall = run_isolated_in_with_env(
            temporary.path(),
            &project,
            &["--yes", "uninstall", &initial_tool],
            &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
        );
        assert!(uninstall.status.success(), "{uninstall:?}");
    }
}

#[cfg(unix)]
#[test]
fn use_preserves_unique_indirect_project_key_for_preinstalled_backend() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\n\"tool.node\" = \"node@1.0.0\"\n",
    )
    .unwrap();

    let install = temporary.path().join("installs/node/1.0.0");
    let node_bin = install.join("bin/node");
    write_executable(&node_bin, "#!/bin/sh\nexit 0\n");
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let shim_bin_dir = temporary.path().join("bin");
    write_executable(
        &shim_bin_dir.join("osdk-shim"),
        "#!/bin/sh\nprintf 'shim placeholder\\n'\n",
    );
    let data_bin = temporary.path().join("data/bin");
    std::fs::create_dir_all(&data_bin).unwrap();
    std::os::unix::fs::symlink(shim_bin_dir.join("osdk-shim"), data_bin.join("osdk-shim")).unwrap();

    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["--offline", "use", "tool.node"],
        &[
            ("PATH", shim_bin_dir.to_str().unwrap()),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let config = std::fs::read_to_string(project.join("osdk.toml")).unwrap();
    assert!(
        config.contains("\"tool.node\" = \"node@1.0.0\""),
        "{config}"
    );
    assert!(!config.contains("\nnode = "), "{config}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("pinned tool.node@1.0.0"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn global_use_rejects_indirect_npm_alias_without_reading_project_config() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[tools]\n\"tool.fixture\" = { version = \"npm:fixture-cli@1.2.3\", installer = \"pnpm\" }\n",
    )
    .unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\n\"tool.fixture\" = { version = \"npm:fixture-cli@9.9.9\", installer = \"npm\" }\n",
    )
    .unwrap();

    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["use", "--global", "tool.fixture"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("global npm package aliases are not supported"),
        "{stderr}"
    );
    let config = std::fs::read_to_string(temporary.path().join("config/config.toml")).unwrap();
    assert!(config.contains("installer = \"pnpm\""), "{config}");
    assert!(!config.contains("9.9.9"), "{config}");
}

#[cfg(unix)]
#[test]
fn artifact_lock_reinstalls_offline_and_rejects_tampering() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"1.0.0\"\n").unwrap();

    let archive = temp
        .path()
        .join("cache/downloads/node/1.0.0/node-fixture.tar.gz");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    {
        let file = std::fs::File::create(&archive).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        let contents = b"#!/bin/sh\nprintf 'locked-node\\n'\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "node-fixture/bin/node", &contents[..])
            .unwrap();
        tar.finish().unwrap();
    }
    let checksum =
        osdk_core::pipeline::verify::hash_file(&archive, osdk_core::pipeline::HashAlgo::Sha256)
            .unwrap();
    let install = temp.path().join("installs/node/1.0.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    std::fs::write(
        install.join(".osdk-artifact.json"),
        format!(
            "{{\"url\":\"https://invalid.example/node-fixture.tar.gz\",\"file_name\":\"node-fixture.tar.gz\",\"checksum\":\"sha256:{checksum}\"}}"
        ),
    )
    .unwrap();

    let lock = run_isolated_in(temp.path(), &project, &["--offline", "lock"]);
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    let lock_path = project.join("osdk.lock");
    let lockfile = std::fs::read_to_string(&lock_path).unwrap();
    assert!(lockfile.contains("file_name = \"node-fixture.tar.gz\""));
    assert!(lockfile.contains(&format!("checksum = \"sha256:{checksum}\"")));

    std::fs::remove_dir_all(&install).unwrap();
    let reinstall = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(
        reinstall.status.success(),
        "{}",
        String::from_utf8_lossy(&reinstall.stderr)
    );
    let node = install.join("bin/node");
    assert!(node.is_file());
    assert_ne!(
        std::fs::metadata(&node).unwrap().permissions().mode() & 0o111,
        0
    );

    std::fs::remove_dir_all(&install).unwrap();
    let tampered = lockfile.replace(
        &format!("sha256:{checksum}"),
        &format!("sha256:{}", "0".repeat(64)),
    );
    std::fs::write(&lock_path, tampered).unwrap();
    let rejected = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("checksum mismatch"));
}

#[cfg(unix)]
#[test]
fn http_artifact_lock_restarts_and_reinstalls_offline() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let backend = "http:https://downloads.example.test/tool-{version}";
    let bytes = b"#!/bin/sh\nprintf 'http-replay\n'\n";
    let digest =
        osdk_core::pipeline::verify::hash_bytes(bytes, osdk_core::pipeline::HashAlgo::Sha256);
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[tools.{backend:?}]\nversion = \"1.2.3\"\nsha256 = {digest:?}\nkind = \"file\"\nrename = \"fixture-http\"\n"
        ),
    )
    .unwrap();
    let mut version = osdk_core::version::ToolVersion::new(backend, "1.2.3");
    version.options = std::collections::BTreeMap::from([
        ("sha256".into(), digest.clone()),
        ("kind".into(), "file".into()),
        ("rename".into(), "fixture-http".into()),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
            "https://downloads.example.test/tool-1.2.3".into(),
        ),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(),
            "tool-1.2.3".into(),
        ),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
            format!("sha256:{digest}"),
        ),
    ]);
    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
        "OSDK_STORE_DIR" => Some(temp.path().join("store").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(temp.path().join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    let locator = osdk_core::backend::http::HttpBackend::install_locator_for(
        &dirs,
        osdk_core::platform::Platform::current(),
        backend,
        &version,
    )
    .unwrap();
    let cached =
        osdk_core::pipeline::dynamic_artifact_cache_path(&dirs, &locator, "tool-1.2.3").unwrap();
    std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
    std::fs::write(&cached, bytes).unwrap();
    let trusted = project.to_string_lossy().into_owned();

    let install = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["--offline", "install"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        install.status.success(),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );
    let lock = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["--offline", "lock"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    assert!(std::fs::read_to_string(project.join("osdk.lock"))
        .unwrap()
        .contains("https://downloads.example.test/tool-1.2.3"));

    std::fs::remove_dir_all(locator.install_root()).unwrap();
    let reinstall = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["--offline", "install"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        reinstall.status.success(),
        "{}",
        String::from_utf8_lossy(&reinstall.stderr)
    );
    let executable = locator.install_root().join("bin/fixture-http");
    assert_eq!(
        Command::new(executable).output().unwrap().stdout,
        b"http-replay\n"
    );
}

#[cfg(unix)]
#[test]
fn task_installs_a_missing_declared_lazy_tool_before_running() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let backend = "http:https://downloads.example.test/task-tool-{version}";
    let bytes = b"#!/bin/sh\nprintf 'task-tool-ready\\n'\n";
    let digest =
        osdk_core::pipeline::verify::hash_bytes(bytes, osdk_core::pipeline::HashAlgo::Sha256);
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[sources]\nselection = \"ordered\"\n\n[tools.{backend:?}]\nversion = \"1.2.3\"\nlazy = true\nsha256 = {digest:?}\nkind = \"file\"\nrename = \"fixture-task-tool\"\n\n[tasks.check]\nrun = [{{ argv = [\"fixture-task-tool\"] }}]\ntools = [{backend:?}]\n"
        ),
    )
    .unwrap();

    let mut version = osdk_core::version::ToolVersion::new(backend, "1.2.3");
    version.options = std::collections::BTreeMap::from([
        ("sha256".into(), digest.clone()),
        ("kind".into(), "file".into()),
        ("rename".into(), "fixture-task-tool".into()),
    ]);
    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
        "OSDK_STORE_DIR" => Some(temp.path().join("store").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(temp.path().join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    let locator = osdk_core::backend::http::HttpBackend::install_locator_for(
        &dirs,
        osdk_core::platform::Platform::current(),
        backend,
        &version,
    )
    .unwrap();
    let cached =
        osdk_core::pipeline::dynamic_artifact_cache_path(&dirs, &locator, "task-tool-1.2.3")
            .unwrap();
    std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
    std::fs::write(&cached, bytes).unwrap();
    let trusted = project.to_string_lossy().into_owned();

    let default_install = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["--offline", "install", "--no-deps"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        default_install.status.success(),
        "{}",
        String::from_utf8_lossy(&default_install.stderr)
    );
    assert!(
        !locator.install_root().exists(),
        "a bare install must leave the lazy tool absent"
    );

    let preview = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["--offline", "run", "--no-deps", "--dry-run", "check"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(
        !locator.install_root().exists(),
        "a dry run must not install its task tools"
    );
    assert!(
        String::from_utf8_lossy(&preview.stdout).contains("tools: http:"),
        "{}",
        String::from_utf8_lossy(&preview.stdout)
    );

    let untrusted = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "run", "--no-deps", "check"],
    );
    assert!(!untrusted.status.success());
    assert!(
        String::from_utf8_lossy(&untrusted.stderr).contains("project config is not trusted"),
        "{}",
        String::from_utf8_lossy(&untrusted.stderr)
    );
    assert!(
        !locator.install_root().exists(),
        "the late install trust gate must run before acquiring the task tool"
    );

    let run = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["--offline", "run", "--no-deps", "check"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", &trusted)],
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(locator.install_root().join(".osdk-complete").is_file());
    let stdout = String::from_utf8(run.stdout).unwrap();
    assert!(stdout.contains("installing task tools:"), "{stdout}");
    assert!(stdout.contains("task-tool-ready"), "{stdout}");
}

#[test]
fn locked_evidence_is_not_trusted_without_cached_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let artifact_bytes = b"locked tool fixture";
    let checksum = osdk_core::pipeline::verify::hash_bytes(
        artifact_bytes,
        osdk_core::pipeline::HashAlgo::Sha256,
    );
    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
        "OSDK_STORE_DIR" => Some(temp.path().join("store").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(temp.path().join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    let mut version = osdk_core::version::ToolVersion::new("github:example/tool", "1.0.0");
    version.options.extend(std::collections::BTreeMap::from([
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
            "https://invalid.example/tool".into(),
        ),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(),
            "tool".into(),
        ),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
            format!("sha256:{checksum}"),
        ),
    ]));
    let locator = osdk_core::backend::github::github_install_locator_for(
        &dirs,
        osdk_core::platform::Platform::current(),
        "github:example/tool",
        &version,
    )
    .unwrap();
    let artifact =
        osdk_core::pipeline::dynamic_artifact_cache_path(&dirs, &locator, "tool").unwrap();
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::write(&artifact, artifact_bytes).unwrap();
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            r#"schema = 1

[platforms.{platform}.tools."github:example/tool"]
request = "1.0.0"
version = "1.0.0"

[platforms.{platform}.tools."github:example/tool".artifact]
url = "https://invalid.example/tool"
file_name = "tool"
checksum = "sha256:{checksum}"

[[platforms.{platform}.tools."github:example/tool".artifact.evidence]]
kind = "sigstore-bundle"
repository = "example/tool"
issuer = "https://token.actions.githubusercontent.com"
digest = "sha256:{checksum}"
"#,
            platform = platform_key(),
        ),
    )
    .unwrap();

    let output = run_isolated_in(
        temp.path(),
        &project,
        &["--offline", "--attestations", "required", "install"],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no cached bundle"),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!temp
        .path()
        .join("installs/github/example/tool/1.0.0/.osdk-complete")
        .exists());
}

#[cfg(unix)]
fn write_fake_managed_npm(root: &Path, version: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    let bin = root.join(format!("installs/node/{version}/bin"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.parent().unwrap().join(".osdk-complete"), b"").unwrap();
    let node = bin.join("node");
    std::fs::write(&node, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let npm = bin.join("npm");
    std::fs::write(&npm, script).unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn isolated_npm_registry_fixture_with_policy(native: bool, policy: Option<&str>) {
    isolated_npm_registry_fixture(native, policy, false);
}

#[cfg(unix)]
fn isolated_npm_registry_fixture(native: bool, policy: Option<&str>, prefix: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let fallback = format!("http://{address}/fallback/");
    let private = format!("http://{address}/private/");
    let (base, path) = if native {
        (&private, "/private/")
    } else {
        (&fallback, "/fallback/")
    };
    let tarball = format!("{base}fixture-tool/-/fixture-tool-1.2.3.tgz");
    let integrity = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    let server = std::thread::spawn({
        let tarball = tarball.clone();
        move || {
            for (suffix, body) in [
                (
                    "",
                    r#"{"dist-tags":{"latest":"1.2.3"},"versions":{"1.2.3":{}}}"#.to_string(),
                ),
                (
                    "/1.2.3",
                    serde_json::json!({ "dist": { "tarball": tarball, "integrity": integrity } })
                        .to_string(),
                ),
            ] {
                let mut stream = accept_fixture_connection(&listener, "synthetic npm registry");
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(
                    request.starts_with(&format!("GET {path}fixture-tool{suffix} ")),
                    "{request}"
                );
                assert!(!request.to_ascii_lowercase().contains("\r\nauthorization:"));
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        }
    });
    std::fs::create_dir(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        format!(
            r#"
[tools]
node = "20.0.0"
[sources]
selection = "{selection}"
[sources."npm:fixture-tool"]
disable = ["npm", "npmmirror"]
[[sources."npm:fixture-tool".custom]]
id = "fallback"
kind = "custom"
download_url = "{fallback}"
index_url = "{fallback}probe"
"#,
            selection = if native { "auto" } else { "ordered" }
        ),
    )
    .unwrap();
    let npmrc = format!("registry={private}\n//{address}/private/:_authToken=fixture-no-copy\n");
    if let Some(policy) = policy {
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("home/.npmrc"), policy).unwrap();
    }
    let native_config = if prefix {
        root.join("npm-prefix/etc/npmrc")
    } else {
        root.join("home/.npmrc")
    };
    if native {
        std::fs::create_dir_all(native_config.parent().unwrap()).unwrap();
        std::fs::write(&native_config, &npmrc).unwrap();
    }
    write_fake_managed_npm(
        root,
        "20.0.0",
        &format!(
            r#"#!/bin/sh
set -eu
test ! -s "$NPM_CONFIG_USERCONFIG"
test ! -s "$NPM_CONFIG_GLOBALCONFIG"
test -z "${{NPM_TOKEN:-}}"
selected=
for arg do
  if [ "$arg" = '--registry={base}' ]; then selected=yes; fi
done
test "$selected" = yes
/usr/bin/grep -Fx 'registry={base}' .npmrc
mkdir -p node_modules/.bin node_modules/fixture-tool
printf '%s' '{{"name":"fixture-tool","version":"1.2.3","bin":{{"fixture-tool":"cli.js"}}}}' > node_modules/fixture-tool/package.json
printf '#!/bin/sh\nexit 0\n' > node_modules/fixture-tool/cli.js
chmod +x node_modules/fixture-tool/cli.js
ln -s ../fixture-tool/cli.js node_modules/.bin/fixture-tool
printf '%s' '{{"lockfileVersion":3,"packages":{{"node_modules/fixture-tool":{{"version":"1.2.3","resolved":"{tarball}","integrity":"{integrity}"}}}}}}' > package-lock.json
"#
        ),
    );
    let prefix_path = root.join("npm-prefix");
    let mut extra = vec![("PATH", "/usr/bin:/bin"), ("NPM_TOKEN", "fixture-no-copy")];
    if prefix {
        extra.push(("NPM_CONFIG_PREFIX", prefix_path.to_str().unwrap()));
    }
    let installed =
        run_isolated_in_with_env(root, root, &["install", "npm:fixture-tool@1"], &extra);
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    server.join().unwrap();
    let installer_config = walkdir::WalkDir::new(root.join("installs/npm/fixture-tool"))
        .into_iter()
        .filter_map(Result::ok)
        .find(|entry| entry.file_name() == ".npmrc")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(installer_config.path())
            .unwrap()
            .trim(),
        format!("registry={base}")
    );
    if native {
        assert_eq!(std::fs::read_to_string(&native_config).unwrap(), npmrc);
    }
}

#[cfg(unix)]
#[test]
fn synthetic_npm_uses_prefix_registry_for_lookup_and_install() {
    isolated_npm_registry_fixture(true, None, true);
}

#[cfg(unix)]
#[test]
fn synthetic_npm_policy_only_keeps_default_install_route() {
    for policy in [
        "@scope:registry=https://scope.example.test/\n",
        "proxy=http://proxy.example.test\n",
        "cafile=/private/ca.pem\n",
        "strict-ssl=false\n",
    ] {
        isolated_npm_registry_fixture_with_policy(false, Some(policy));
    }
}

#[cfg(unix)]
#[test]
fn synthetic_npm_uses_native_registry_for_lookup_and_install_without_credentials() {
    isolated_npm_registry_fixture_with_policy(true, None);
}

#[cfg(unix)]
#[test]
fn synthetic_npm_without_native_registry_uses_osdk_sources() {
    isolated_npm_registry_fixture_with_policy(false, None);
}

#[cfg(unix)]
#[test]
fn node_package_migration_dry_run_uses_managed_npm_and_filters_packages() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("npm.log");
    let source_script = format!(
        r#"#!/bin/sh
printf '%s|%s\n' "$PATH" "$*" >> '{}'
printf '%s\n' '{{"dependencies":{{"npm":{{"version":"10.0.0"}},"eslint":{{"version":"9.1.0"}},"native-addon":{{"version":"1.0.0","gypfile":true}}}}}}'
"#,
        log.display()
    );
    let target_script = format!(
        r#"#!/bin/sh
printf '%s|%s\n' "$PATH" "$*" >> '{}'
printf '%s\n' '{{"dependencies":{{}}}}'
"#,
        log.display()
    );
    write_fake_managed_npm(temp.path(), "20.0.0", &source_script);
    write_fake_managed_npm(temp.path(), "22.0.0", &target_script);

    let output = run_isolated(
        temp.path(),
        &[
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to",
            "22.0.0",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("would install eslint@9.1.0"));
    assert!(stdout.contains("skip npm itself"));
    assert!(stdout.contains("skip native"));
    assert!(stdout.contains("dry-run only"));
    let calls = std::fs::read_to_string(log).unwrap();
    assert!(calls.contains("installs/node/20.0.0/bin"));
    assert!(calls.contains("installs/node/22.0.0/bin"));
    assert!(!calls.contains("install -g"));
}

#[cfg(unix)]
#[test]
fn node_package_migration_apply_installs_the_plan() {
    let temp = tempfile::tempdir().unwrap();
    let installed = temp.path().join("installed-specs");
    let source_script = r#"#!/bin/sh
printf '{"dependencies":{"eslint":{"version":"9.1.0"}}}\n'
"#;
    let target_script = format!(
        r#"#!/bin/sh
if [ "$1" = "ls" ]; then
  printf '{{"dependencies":{{}}}}\n'
elif [ "$1" = "install" ]; then
  printf '%s\n' "$3" > '{}'
fi
"#,
        installed.display()
    );
    write_fake_managed_npm(temp.path(), "20.0.0", source_script);
    write_fake_managed_npm(temp.path(), "22.0.0", &target_script);

    let output = run_isolated(
        temp.path(),
        &[
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to",
            "22.0.0",
            "--apply",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(installed).unwrap().trim(),
        "eslint@9.1.0"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("migrated 1 global package"));
}

#[cfg(unix)]
#[test]
fn failed_node_package_migration_restores_target_packages() {
    use std::os::unix::fs::MetadataExt;

    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path().join("installs/node/22.0.0");
    let original = prefix.join("lib/node_modules/typescript");
    std::fs::create_dir_all(&original).unwrap();
    let original_file = original.join("cli.js");
    std::fs::write(&original_file, "local tarball").unwrap();
    let inode = original_file.metadata().unwrap().ino();
    let calls = temp.path().join("target-calls");
    let source_script = r#"#!/bin/sh
printf '{"dependencies":{"eslint":{"version":"9.1.0"}}}\n'
"#;
    let target_script = format!(
        r#"#!/bin/sh
prefix='{}'
calls='{}'
set -e
printf '%s\n' "$*" >> "$calls"
if [ "$1" = "ls" ]; then
  test ! -e "$prefix/lib/node_modules/eslint" || exit 8
  printf '{{"dependencies":{{"typescript":{{"version":"5.5.0"}}}}}}\n'
elif [ "$1" = "install" ] && [ "$3" = "eslint@9.1.0" ]; then
  mkdir "$prefix/lib/node_modules/eslint"
  printf '{{' > "$prefix/lib/node_modules/eslint/package.json"
  ln -s ../lib/node_modules/eslint/cli.js "$prefix/bin/eslint"
  printf '%s\n' 'fixture tarball 404' >&2
  exit 9
fi
"#,
        prefix.display(),
        calls.display()
    );
    write_fake_managed_npm(temp.path(), "20.0.0", source_script);
    write_fake_managed_npm(temp.path(), "22.0.0", &target_script);

    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &[
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to",
            "22.0.0",
            "--apply",
        ],
        &[("PATH", "/usr/bin:/bin")],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("restored"), "{stderr}");
    assert!(stderr.contains("fixture tarball 404"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&original_file).unwrap(),
        "local tarball"
    );
    assert_eq!(original_file.metadata().unwrap().ino(), inode);
    assert!(!prefix.join("lib/node_modules/eslint").exists());
    assert!(prefix.join("bin/eslint").symlink_metadata().is_err());
    let calls = std::fs::read_to_string(calls).unwrap();
    let commands: Vec<_> = calls
        .lines()
        .map(|line| line.split(" --prefix ").next().unwrap())
        .collect();
    assert_eq!(
        commands,
        ["ls -g --depth=0 --json --long", "install -g eslint@9.1.0",]
    );
}

/// Compile a single-file Windows fixture executable with the ambient rustc.
///
/// Returns `false` when this environment cannot produce a runnable `.exe`, so the
/// caller can skip rather than report a product failure.
///
/// # Why a skip and not an assert
///
/// `scripts/windows-wine-tests.sh` runs the `x86_64-pc-windows-gnu` test
/// binaries under Wine, with `RUSTC` pointing at the host's *Linux* rustc. Wine
/// cannot spawn an ELF image, so the compile fails with `Invalid handle.` --
/// which says nothing about the behaviour under test, and indeed all three
/// affected tests pass on a real Windows runner. Treating the missing fixture as
/// "cannot be observed here" keeps the Wine job meaningful for the several dozen
/// tests it *can* execute, instead of leaving three permanent red results that
/// train everyone to ignore the job.
///
/// A failure is still distinguished from an impossibility: a rustc that starts
/// and then rejects the source is a real problem and panics.
#[cfg(windows)]
fn compile_windows_fixture(source: &Path, output: &Path, crate_name: &str) -> bool {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let compile = Command::new(&rustc)
        .args(["--crate-name", crate_name, "--edition", "2021", "-O"])
        .arg(source)
        .arg("-o")
        .arg(output)
        .output();
    let compile = match compile {
        Ok(compile) => compile,
        Err(error) => {
            // Could not even start the compiler: the only known cause is the
            // cross-execution mismatch described above.
            eprintln!(
                "skipping: cannot spawn `{rustc}` to build the {crate_name} fixture \
                 ({error}); a Windows test binary running under Wine cannot execute \
                 the host's Linux rustc"
            );
            return false;
        }
    };
    // rustc ran. A rejected source is a genuine fault in the fixture, not an
    // environment limitation, so do not let it pass as a skip.
    assert!(
        compile.status.success(),
        "building the {crate_name} fixture failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    // A cross-compiled ELF named `.exe` would load nowhere; make sure something
    // was actually produced before promising the caller a usable fixture.
    assert!(
        output.is_file(),
        "the {crate_name} fixture reported success but produced no file at {}",
        output.display()
    );
    true
}

/// A stand-in rustup that appends the delegate environment it received, so a
/// test can assert on the mirror osdk actually passed down.
///
/// Windows needs a real executable here (osdk resolves `rustup.exe`, and the
/// loader rejects a batch file under that name), so the recorder is compiled
/// with the rustc that is already running the test.
///
/// `None` means this environment cannot build that executable at all (see
/// [`compile_windows_fixture`]); the caller skips instead of failing.
#[cfg(windows)]
fn write_fake_rustup(root: &Path, project: &Path, toolchain: &str) -> Option<PathBuf> {
    let rustup = root.join("data/cargo/bin/rustup.exe");
    std::fs::create_dir_all(rustup.parent().unwrap()).unwrap();
    let log = root.join("rustup-calls.log");
    let source = root.join("fake-rustup.rs");
    // The log path and canned `override list` output are baked in as literals so
    // the recorder needs no environment of its own.
    std::fs::write(
        &source,
        format!(
            r##"
fn main() {{
    use std::io::Write;
    let log = std::path::PathBuf::from(r#"{log}"#);
    let var = |key: &str| std::env::var(key).unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .unwrap();
    writeln!(
        file,
        "{{}}|{{}}|{{}}|{{}}|{{}}",
        var("RUSTUP_HOME"),
        var("CARGO_HOME"),
        var("RUSTUP_DIST_SERVER"),
        var("RUSTUP_UPDATE_ROOT"),
        args.join(" ")
    )
    .unwrap();
    let joined = args.join(" ");
    if joined.starts_with("component list") {{
        print!("rustfmt-x86_64-pc-windows-msvc (installed)\n");
    }} else if joined.starts_with("target list") {{
        print!("x86_64-pc-windows-msvc (installed)\n");
    }} else if joined.starts_with("check") {{
        print!("stable - Up to date\n");
    }} else if joined.starts_with("override list") {{
        print!("{{:<40}}\t{{:<20}}\n", r#"{project}"#, "{toolchain}");
    }}
}}
"##,
            log = log.display(),
            project = project.display()
        ),
    )
    .unwrap();
    if !compile_windows_fixture(&source, &rustup, "fake_rustup") {
        return None;
    }
    Some(rustup)
}

/// Always `Some` on Unix: a shell script needs no compiler. The `Option` exists
/// only so both platforms present one signature to the call sites.
#[cfg(unix)]
fn write_fake_rustup(root: &Path, project: &Path, toolchain: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let rustup = root.join("data/cargo/bin/rustup");
    std::fs::create_dir_all(rustup.parent().unwrap()).unwrap();
    let log = root.join("rustup-calls.log");
    std::fs::write(
        &rustup,
        format!(
            r#"#!/bin/sh
printf '%s|%s|%s|%s|%s\n' "$RUSTUP_HOME" "$CARGO_HOME" "$RUSTUP_DIST_SERVER" "$RUSTUP_UPDATE_ROOT" "$*" >> '{}'
case "$1 $2" in
  "component list") printf 'rustfmt-x86_64-unknown-linux-gnu (installed)\n' ;;
  "target list") printf 'x86_64-unknown-linux-gnu (installed)\n' ;;
  "check ") printf 'stable - Up to date\n' ;;
  "override list") printf '%-40s\t%-20s\n' '{}' '{toolchain}' ;;
esac
"#,
            log.display(),
            project.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
    Some(rustup)
}

#[cfg(unix)]
#[test]
fn rust_lifecycle_commands_use_isolated_rustup_and_repair_markers() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // Unix-only test: the fixture is a shell script and cannot fail to build.
    write_fake_rustup(temp.path(), &project, "stable")
        .expect("the unix fixture is always available");
    std::fs::create_dir_all(temp.path().join("data/rustup/toolchains/stable/bin")).unwrap();
    let stale = temp.path().join("installs/rust/stale");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join(".osdk-complete"), b"").unwrap();

    for args in [
        vec![
            "rust",
            "component",
            "add",
            "rustfmt",
            "--toolchain",
            "stable",
        ],
        vec![
            "rust",
            "component",
            "remove",
            "rustfmt",
            "--toolchain",
            "stable",
        ],
        vec!["rust", "component", "list", "--toolchain", "stable"],
        vec![
            "rust",
            "target",
            "add",
            "x86_64-pc-windows-gnu",
            "--toolchain",
            "stable",
        ],
        vec![
            "rust",
            "target",
            "remove",
            "x86_64-pc-windows-gnu",
            "--toolchain",
            "stable",
        ],
        vec!["rust", "target", "list", "--toolchain", "stable"],
        vec!["rust", "check", "--repair"],
    ] {
        let output = run_isolated_in(temp.path(), &project, &args);
        assert!(
            output.status.success(),
            "args={args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let calls = std::fs::read_to_string(temp.path().join("rustup-calls.log")).unwrap();
    let rustup_home = temp.path().join("data/rustup").display().to_string();
    let cargo_home = temp.path().join("data/cargo").display().to_string();
    for line in calls.lines() {
        assert!(line.starts_with(&format!("{rustup_home}|{cargo_home}|")));
    }
    assert!(calls.contains("component add rustfmt --toolchain stable"));
    assert!(calls.contains("target add x86_64-pc-windows-gnu --toolchain stable"));
    assert!(calls.contains("|check"));
    assert!(temp
        .path()
        .join("installs/rust/stable/.osdk-complete")
        .is_file());
    assert!(!stale.exists());
}

#[cfg(unix)]
#[test]
fn rust_override_import_export_and_toolchain_link_are_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "").unwrap();
    // Unix-only test: the fixture is a shell script and cannot fail to build.
    let toolchain = "local-dev";
    write_fake_rustup(temp.path(), &project, toolchain)
        .expect("the unix fixture is always available");

    let import = run_isolated_in(temp.path(), &project, &["rust", "override", "import"]);
    assert!(
        import.status.success(),
        "{}",
        String::from_utf8_lossy(&import.stderr)
    );
    let config = std::fs::read_to_string(project.join("osdk.toml")).unwrap();
    assert!(config.contains("rust = \"local-dev\""));

    let export = run_isolated_in(temp.path(), &project, &["rust", "override", "export"]);
    assert!(
        export.status.success(),
        "{}",
        String::from_utf8_lossy(&export.stderr)
    );

    let linked = temp.path().join("custom-rust");
    std::fs::create_dir_all(linked.join("bin")).unwrap();
    let link = run_isolated_in(
        temp.path(),
        &project,
        &[
            "rust",
            "toolchain",
            "link",
            "local-dev",
            &linked.to_string_lossy(),
        ],
    );
    assert!(
        link.status.success(),
        "{}",
        String::from_utf8_lossy(&link.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("installs/rust/local-dev/.osdk-linked")).unwrap(),
        std::fs::canonicalize(&linked)
            .unwrap()
            .display()
            .to_string()
    );
    let calls = std::fs::read_to_string(temp.path().join("rustup-calls.log")).unwrap();
    assert!(calls.contains("override list"));
    assert!(calls.contains("override set local-dev --path"));
    assert!(calls.contains("toolchain link local-dev"));
}

#[test]
fn rust_override_import_writes_the_sibling_project() {
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("A");
    let b = temp.path().join("B");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let a_config = a.join("osdk.toml");
    let b_config = b.join("osdk.toml");
    let original = b"# Keep project A's pin.\n[tools]\nrust = '1.91.1'\n";
    std::fs::write(&a_config, original).unwrap();
    std::fs::write(&b_config, "[tools]\nrust = \"1.93.0\"\n").unwrap();
    let toolchain = "linked-rust-for-sibling-import";
    if write_fake_rustup(temp.path(), &b, toolchain).is_none() {
        return;
    }

    let output = run_isolated_in(temp.path(), &a, &["rust", "override", "import", "../B"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(&b_config).unwrap(),
        format!("[tools]\nrust = \"{toolchain}\"\n")
    );
    assert_eq!(std::fs::read(a_config).unwrap(), original);
    let written = dunce::canonicalize(b_config).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.trim_end().ends_with(&*written.to_string_lossy()),
        "{stdout}"
    );
}

#[test]
fn rust_override_import_requires_a_project_for_the_target() {
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("A");
    let b = temp.path().join("B");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let a_config = a.join("osdk.toml");
    let original = b"[tools]\nrust = \"1.91.1\"\n";
    std::fs::write(&a_config, original).unwrap();
    if write_fake_rustup(temp.path(), &b, "linked-rust-for-sibling-import").is_none() {
        return;
    }

    for (cwd, args) in [
        (&a, &["rust", "override", "import", "../B"][..]),
        (&b, &["rust", "override", "import"][..]),
    ] {
        let output = run_isolated_in(temp.path(), cwd, args);
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let target = dunce::canonicalize(&b).unwrap();
        assert!(
            stderr.contains(&format!(
                "no osdk project config found for {}",
                target.display()
            )),
            "{stderr}"
        );
        assert_eq!(std::fs::read(&a_config).unwrap(), original);
        assert!(!b.join("osdk.toml").exists());
    }
}

#[test]
fn rust_override_import_writes_the_external_project_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bound = root.join("bound");
    let child = bound.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let toolchain = "local-dev";
    if write_fake_rustup(root, &child, toolchain).is_none() {
        return;
    }
    let add = run_isolated(root, &["project", "add", "bound"]);
    assert!(add.status.success(), "{add:?}");
    let [binding]: [_; 1] = osdk_core::project::list_bindings(&root.join("config"))
        .unwrap()
        .try_into()
        .expect("one external project");

    let output = run_isolated(root, &["rust", "override", "import", "bound/child"]);
    assert!(output.status.success(), "{output:?}");
    assert!(std::fs::read_to_string(&binding.config_path)
        .unwrap()
        .contains("rust = \"local-dev\""));
    assert!(!bound.join("osdk.toml").exists());
    assert!(!child.join("osdk.toml").exists());
    assert!(!root.join("osdk.toml").exists());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .trim_end()
            .ends_with(&*binding.config_path.to_string_lossy()),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn exec_passes_the_registered_rust_toolchain_to_the_cargo_proxy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    let linked = root.join("local-sysroot");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(linked.join("bin")).unwrap();
    write_fake_rustup(root, &project, "local-dev").expect("the unix fixture is always available");
    let link = run_isolated(
        root,
        &[
            "rust",
            "toolchain",
            "link",
            "local-dev",
            linked.to_str().unwrap(),
        ],
    );
    assert!(link.status.success(), "{:?}", link);
    std::fs::write(project.join("osdk.toml"), "[tools]\nrust = 'local-dev'\n").unwrap();
    write_executable(
        &root.join("data/cargo/bin/cargo"),
        "#!/bin/sh\nprintf '%s|%s\\n' \"$RUSTUP_TOOLCHAIN\" \"$*\"\n",
    );

    let output = run_isolated_in_with_env(
        root,
        &project,
        &["exec", "--", "cargo", "build", "--offline"],
        &[("RUSTUP_TOOLCHAIN", "stable")],
    );
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "local-dev|build --offline\n"
    );
}

#[cfg(unix)]
#[test]
fn install_rust_repairs_a_completion_marker_without_a_toolchain() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let host = osdk_core::platform::Platform::current().llvm_triple();
    let marker = root.join("installs/rust/1.98.0");
    let cargo_home = root.join("data/cargo");
    let toolchains = root.join("data/rustup/toolchains");
    std::fs::create_dir_all(&marker).unwrap();
    std::fs::write(marker.join(".osdk-complete"), "").unwrap();
    std::fs::create_dir_all(toolchains.join("1.98.0-decoy")).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = '1.98.0'\n").unwrap();
    write_executable(
        &cargo_home.join("bin/rustup"),
        &format!(
            r#"#!/bin/sh
set -eu
[ "$*" = 'toolchain install 1.98.0 --profile minimal' ]
bin="$RUSTUP_HOME/toolchains/1.98.0-{host}/bin"
/bin/mkdir -p "$bin"
printf '#!/bin/sh\nexit 0\n' > "$bin/rustc"
printf '#!/bin/sh\nprintf "cargo 1.98.0\\n"\n' > "$bin/cargo"
/bin/chmod +x "$bin/rustc" "$bin/cargo"
printf '%s\n' "$*" > "$RUSTUP_HOME/install-called"
"#
        ),
    );
    write_executable(
        &cargo_home.join("bin/cargo"),
        &format!(
            "#!/bin/sh\n[ \"$RUSTUP_TOOLCHAIN\" = '1.98.0' ] || exit 99\nexec \"$RUSTUP_HOME/toolchains/1.98.0-{host}/bin/cargo\" \"$@\"\n"
        ),
    );
    let reshim = run_isolated(root, &["reshim"]);
    assert!(reshim.status.success(), "{reshim:?}");
    let shim = root.join("data/shims/cargo");
    let run_shim = || {
        let mut command = isolated_command(root, root, &shim);
        command
            .arg("--version")
            .env("OSDK_OFFLINE", "true")
            .env("RUSTUP_AUTO_INSTALL", "1");
        run_with_timeout(command, ISOLATED_COMMAND_TIMEOUT)
    };
    let absent = run_shim();
    assert_eq!(absent.status.code(), Some(1), "{absent:?}");
    assert!(String::from_utf8_lossy(&absent.stderr).contains("rust@1.98.0` is not installed"));
    assert!(!root.join("data/rustup/install-called").exists());

    let installed = run_isolated(
        root,
        &[
            "--source",
            "official",
            "install",
            "rust@1.98.0",
            "-o",
            "profile=minimal",
        ],
    );
    assert!(installed.status.success(), "{installed:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("data/rustup/install-called")).unwrap(),
        "toolchain install 1.98.0 --profile minimal\n"
    );
    assert!(marker.join(".osdk-complete").is_file());
    let recovered = run_shim();
    assert!(recovered.status.success(), "{recovered:?}");
    assert_eq!(recovered.stdout, b"cargo 1.98.0\n");
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn install_rust_short_name_materializes_requested_components_and_targets() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let host = osdk_core::platform::Platform::current().llvm_triple();
    let toolchain = root.join(format!("data/rustup/toolchains/stable-{host}"));
    let marker = root.join("installs/rust/stable-gnu/.osdk-complete");
    let rustfmt = toolchain.join("bin/rustfmt");
    let target_std = toolchain.join("lib/rustlib/wasm32-unknown-unknown/lib/libstd.rlib");
    write_executable(
        &root.join("data/cargo/bin/rustup"),
        &format!(
            r#"#!/bin/sh
set -eu
root="$RUSTUP_HOME/toolchains/stable-{host}"
rustlib="$root/lib/rustlib"
/bin/mkdir -p "$RUSTUP_HOME"
printf '%s\n' "$*" >> "$RUSTUP_HOME/install-calls"
case "$*" in
  'toolchain install stable --profile minimal')
    /bin/mkdir -p "$root/bin" "$rustlib"
    /bin/touch "$root/bin/rustc"
    printf '[[components]]\npkg = "rustc"\ntarget = "{host}"\n' > "$rustlib/multirust-config.toml"
    ;;
  'which --toolchain stable-gnu rustc')
    [ "$RUSTUP_AUTO_INSTALL" = 0 ]
    printf '%s\n' "$root/bin/rustc"
    ;;
  'toolchain install stable-gnu --profile minimal --component rustfmt --target wasm32-unknown-unknown')
    /bin/sed -i 's/old-stable-commit/new-stable-commit/' "$root/bin/rustc"
    /bin/touch "$RUSTUP_HOME/updated-compiler"
    /bin/touch "$root/bin/rustfmt"
    /bin/mkdir -p "$rustlib/wasm32-unknown-unknown/lib"
    /bin/touch "$rustlib/wasm32-unknown-unknown/lib/libstd.rlib"
    ;;
  'component add rustfmt --toolchain stable-gnu')
    if [ "${{INCOMPLETE_INSTALL:-}}" = 1 ]; then
      exit 0
    fi
    /bin/touch "$root/bin/rustfmt"
    printf '[[components]]\npkg = "rustfmt-preview"\ntarget = "{host}"\n' >> "$rustlib/multirust-config.toml"
    printf '[renames.rustfmt]\nto = "rustfmt-preview"\n' > "$rustlib/multirust-channel-manifest.toml"
    ;;
  'target add wasm32-unknown-unknown --toolchain stable-gnu')
    /bin/mkdir -p "$rustlib/wasm32-unknown-unknown/lib"
    /bin/touch "$rustlib/wasm32-unknown-unknown/lib/libstd.rlib"
    printf '[[components]]\npkg = "rust-std"\ntarget = "wasm32-unknown-unknown"\n' >> "$rustlib/multirust-config.toml"
    ;;
  *) exit 99 ;;
esac
"#
        ),
    );
    let minimal = run_isolated(
        root,
        &[
            "--source",
            "official",
            "install",
            "rust@stable",
            "-o",
            "profile=minimal",
        ],
    );
    assert!(minimal.status.success(), "{minimal:?}");
    assert!(toolchain.join("bin/rustc").is_file());
    assert!(!marker.exists());
    assert!(!rustfmt.exists());
    assert!(!target_std.exists());
    write_executable(
        &toolchain.join("bin/rustc"),
        "#!/bin/sh\nprintf 'rustc 1.97.1 (old-stable-commit 2026-01-01)\\nbinary: rustc\\ncommit-hash: old-stable-commit\\n'\n",
    );
    let compiler_before = Command::new(toolchain.join("bin/rustc"))
        .arg("-vV")
        .output()
        .unwrap();

    let args = [
        "--source",
        "official",
        "install",
        "rust@stable-gnu",
        "-o",
        "profile=minimal",
        "-o",
        "components=rustfmt",
        "-o",
        "targets=wasm32-unknown-unknown",
    ];
    let incomplete = run_isolated_in_with_env(root, root, &args, &[("INCOMPLETE_INSTALL", "1")]);
    assert!(!incomplete.status.success(), "{incomplete:?}");
    assert!(!marker.exists());

    let installed = run_isolated(root, &args);
    assert!(installed.status.success(), "{installed:?}");
    assert!(marker.is_file());
    assert!(rustfmt.is_file());
    assert!(target_std.is_file());
    let compiler_after = Command::new(toolchain.join("bin/rustc"))
        .arg("-vV")
        .output()
        .unwrap();
    assert_eq!(compiler_after.stdout, compiler_before.stdout);
    assert!(!root.join("data/rustup/updated-compiler").exists());
    let calls = std::fs::read_to_string(root.join("data/rustup/install-calls")).unwrap();
    assert!(
        calls.contains("component add rustfmt --toolchain stable-gnu\n"),
        "{calls}"
    );
    assert!(
        calls.contains("target add wasm32-unknown-unknown --toolchain stable-gnu\n"),
        "{calls}"
    );
    assert!(
        !calls.contains("toolchain install stable-gnu --profile minimal"),
        "{calls}"
    );

    std::fs::remove_dir_all(root.join("installs/rust/stable")).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = 'stable'\n").unwrap();
    let query = run_isolated(root, &["where", "rust"]);
    assert!(query.status.success(), "{query:?}");
    assert_eq!(
        Path::new(String::from_utf8(query.stdout).unwrap().trim_end()),
        root.join("installs/rust/stable-gnu")
    );

    let offline = run_isolated_in_with_env(root, root, &args, &[("OSDK_OFFLINE", "true")]);
    assert!(offline.status.success(), "{offline:?}");
    assert!(
        String::from_utf8_lossy(&offline.stdout).contains("already installed"),
        "{offline:?}"
    );
}

#[cfg(unix)]
#[test]
fn where_rust_resolves_project_aliases_like_exec() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    write_fake_rustup(root, &project, "local-dev").expect("the unix fixture is always available");
    for name in ["local-dev", "dev"] {
        let sysroot = root.join("sysroots").join(name);
        write_executable(
            &sysroot.join("bin/rustc"),
            &format!("#!/bin/sh\nprintf '%s\\n' '{name}'\n"),
        );
        let output = run_isolated(
            root,
            &["rust", "toolchain", "link", name, sysroot.to_str().unwrap()],
        );
        assert!(output.status.success(), "{output:?}");
    }

    let aliases = "[alias.tools.rust]\nlocal-dev = 'dev'\nwork = 'dev'\n";
    for selector in ["local-dev", "work", "asdf-fallback"] {
        let config = if selector == "asdf-fallback" {
            std::fs::write(
                project.join(".tool-versions"),
                "rust missing work local-dev\n",
            )
            .unwrap();
            aliases.to_owned()
        } else {
            format!("[tools]\nrust = '{selector}'\n{aliases}")
        };
        std::fs::write(project.join("osdk.toml"), config).unwrap();

        let query = run_isolated_in(root, &project, &["where", "rust"]);
        assert!(query.status.success(), "{selector}: {query:?}");
        assert_eq!(
            Path::new(String::from_utf8(query.stdout).unwrap().trim_end()),
            root.join("installs/rust/dev"),
            "{selector}"
        );
        let run = run_isolated_in(root, &project, &["exec", "--", "rustc", "--version"]);
        assert!(run.status.success(), "{selector}: {run:?}");
        assert_eq!(run.stdout, b"dev\n", "{selector}");
    }
}

#[cfg(unix)]
#[test]
fn uninstall_rust_prefers_the_same_registered_name_as_where() {
    for (ordinary_name, linked_name) in [("1.98.0", "v1.98.0"), ("stable", "latest")] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_fake_rustup(root, root, ordinary_name).expect("the unix fixture is always available");

        let ordinary = root.join("installs/rust").join(ordinary_name);
        std::fs::create_dir_all(&ordinary).unwrap();
        std::fs::write(ordinary.join(".osdk-complete"), "").unwrap();
        let toolchains = root.join("data/rustup/toolchains");
        std::fs::create_dir_all(toolchains.join(ordinary_name).join("bin")).unwrap();
        std::fs::write(
            root.join("osdk.toml"),
            format!("[tools]\nrust = '{ordinary_name}'\n"),
        )
        .unwrap();
        let linked = root.join("linked-sysroot");
        std::fs::create_dir_all(linked.join("bin")).unwrap();
        let registered = run_isolated(
            root,
            &[
                "rust",
                "toolchain",
                "link",
                linked_name,
                linked.to_str().unwrap(),
            ],
        );
        assert!(registered.status.success(), "{registered:?}");
        std::os::unix::fs::symlink(&linked, toolchains.join(linked_name)).unwrap();

        let selector = format!("rust@{linked_name}");
        let registration = root.join("installs/rust").join(linked_name);
        let query = run_isolated(root, &["where", &selector]);
        assert!(query.status.success(), "{query:?}");
        assert_eq!(
            Path::new(String::from_utf8(query.stdout).unwrap().trim_end()),
            registration
        );
        let removal = run_isolated(root, &["--yes", "uninstall", &selector]);
        assert!(removal.status.success(), "{removal:?}");
        assert!(!registration.exists());
        assert!(ordinary.join(".osdk-complete").is_file());
        assert!(linked.join("bin").is_dir());
        let calls = std::fs::read_to_string(root.join("rustup-calls.log")).unwrap();
        assert!(
            calls.contains(&format!("|toolchain uninstall {linked_name}\n")),
            "{calls}"
        );
        assert!(
            !calls.contains(&format!("|toolchain uninstall {ordinary_name}\n")),
            "{calls}"
        );

        let fallback = run_isolated(root, &["where", &selector]);
        assert!(fallback.status.success(), "{fallback:?}");
        assert_eq!(
            Path::new(String::from_utf8(fallback.stdout).unwrap().trim_end()),
            ordinary
        );
    }
}

#[test]
fn uninstall_rust_latest_without_an_install_is_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // No toolchain, no marker: the Latest branch must not print a success for a
    // `stable` registration that does not exist.
    for request in [
        ["--yes", "uninstall", "rust@stable"],
        ["--yes", "uninstall", "rust"],
    ] {
        let output = run_isolated(root, &request);
        assert!(!output.status.success(), "{request:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("no installed rust version matches `stable`"),
            "{request:?}: {output:?}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("uninstalled"),
            "{request:?}: {output:?}"
        );
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn uninstall_rust_latest_removes_the_registered_stable_toolchain() {
    let host = osdk_core::platform::Platform::current().llvm_triple();
    for request in [
        vec!["--yes", "uninstall", "rust@stable"],
        vec!["--yes", "uninstall", "rust"],
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let toolchain = root.join(format!("data/rustup/toolchains/stable-{host}"));
        std::fs::create_dir_all(toolchain.join("bin")).unwrap();
        // `toolchain_root_exists` only accepts a root whose rustc is a real file.
        std::fs::write(toolchain.join("bin/rustc"), "#!/bin/sh\nexit 0\n").unwrap();
        let marker = root.join("installs/rust/stable-gnu");
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), "").unwrap();
        write_executable(
            &root.join("data/cargo/bin/rustup"),
            &format!(
                r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$RUSTUP_HOME/rustup-calls.log"
case "$*" in
  'which --toolchain stable-gnu rustc')
    [ "$RUSTUP_AUTO_INSTALL" = 0 ]
    printf '%s\n' "$RUSTUP_HOME/toolchains/stable-{host}/bin/rustc"
    ;;
  'toolchain uninstall stable-gnu')
    /bin/rm -rf "$RUSTUP_HOME/toolchains/stable-{host}"
    ;;
  *) exit 99 ;;
esac
"#
            ),
        );

        // `where` and `uninstall` must resolve the same registration.
        let query = run_isolated(root, &["where", "rust@stable"]);
        assert!(query.status.success(), "{request:?}: {query:?}");
        assert_eq!(
            Path::new(String::from_utf8(query.stdout).unwrap().trim_end()),
            marker,
            "{request:?}"
        );

        let removal = run_isolated(root, &request);
        assert!(removal.status.success(), "{request:?}: {removal:?}");
        assert!(!marker.exists(), "{request:?}");
        assert!(!toolchain.exists(), "{request:?}");
        let calls = std::fs::read_to_string(root.join("data/rustup/rustup-calls.log")).unwrap();
        assert!(
            calls.contains("toolchain uninstall stable-gnu\n"),
            "{request:?}: {calls}"
        );
        assert!(
            !calls.contains("toolchain uninstall stable\n"),
            "{request:?}: {calls}"
        );
        let listed = run_isolated(root, &["list", "rust"]);
        assert!(listed.status.success(), "{request:?}: {listed:?}");
        assert!(
            !String::from_utf8_lossy(&listed.stdout).contains("stable-gnu"),
            "{request:?}: {listed:?}"
        );
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn uninstall_rust_shared_root_cleanup_follows_the_rustup_result() {
    let host = osdk_core::platform::Platform::current().llvm_triple();
    let shared_names = [
        "stable".to_string(),
        "stable-gnu".to_string(),
        format!("stable-{host}"),
    ];
    // Remove registrations only after rustup has removed the physical root.
    for fail_uninstall in [false, true] {
        for request in [
            vec!["--yes", "uninstall", "rust@stable"],
            vec!["--yes", "uninstall", "rust@stable-gnu"],
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let toolchain = root.join(format!("data/rustup/toolchains/stable-{host}"));
            std::fs::create_dir_all(toolchain.join("bin")).unwrap();
            std::fs::write(toolchain.join("bin/rustc"), "#!/bin/sh\nexit 0\n").unwrap();
            // Three ordinary registrations for the same physical root, the shape
            // left by installing `stable` and then adding targets as `stable-gnu`.
            for name in &shared_names {
                let marker = root.join("installs/rust").join(name);
                std::fs::create_dir_all(&marker).unwrap();
                std::fs::write(marker.join(".osdk-complete"), "").unwrap();
            }
            // An ordinary registration on a different root must survive.
            let other_root = root.join(format!("data/rustup/toolchains/1.98.0-{host}"));
            std::fs::create_dir_all(other_root.join("bin")).unwrap();
            std::fs::write(other_root.join("bin/rustc"), "#!/bin/sh\nexit 0\n").unwrap();
            let other_marker = root.join("installs/rust/1.98.0");
            std::fs::create_dir_all(&other_marker).unwrap();
            std::fs::write(other_marker.join(".osdk-complete"), "").unwrap();
            // Linked registrations keep their literal identity, including when the
            // linked directory has already vanished.
            let linked_sysroot = root.join("sysroots/local-dev");
            std::fs::create_dir_all(linked_sysroot.join("bin")).unwrap();
            for (name, target) in [
                ("local-dev", linked_sysroot.as_path()),
                ("dangling", root.join("sysroots/gone").as_path()),
            ] {
                let marker = root.join("installs/rust").join(name);
                std::fs::create_dir_all(&marker).unwrap();
                std::fs::write(marker.join(".osdk-complete"), "").unwrap();
                std::fs::write(marker.join(".osdk-linked"), target.display().to_string()).unwrap();
            }
            let uninstall_case = if fail_uninstall {
                "echo 'simulated rustup uninstall failure' >&2; exit 1".to_string()
            } else {
                format!("/bin/rm -rf \"$RUSTUP_HOME/toolchains/stable-{host}\"")
            };
            write_executable(
                &root.join("data/cargo/bin/rustup"),
                &format!(
                    r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$RUSTUP_HOME/rustup-calls.log"
case "$*" in
  'which --toolchain stable-gnu rustc')
    [ "$RUSTUP_AUTO_INSTALL" = 0 ]
    printf '%s\n' "$RUSTUP_HOME/toolchains/stable-{host}/bin/rustc"
    ;;
  'toolchain uninstall stable'|'toolchain uninstall stable-gnu'|'toolchain uninstall stable-{host}')
    {uninstall_case}
    ;;
  *) exit 99 ;;
esac
"#
                ),
            );

            let removal = run_isolated(root, &request);
            // The CLI really drove the isolated rustup, not a real one on PATH.
            let calls = std::fs::read_to_string(root.join("data/rustup/rustup-calls.log")).unwrap();
            assert!(
                calls
                    .lines()
                    .any(|line| line.starts_with("toolchain uninstall ")),
                "{request:?} (fail={fail_uninstall}): rustup was never asked to uninstall: {calls}"
            );

            if fail_uninstall {
                assert!(!removal.status.success(), "{request:?}: {removal:?}");
                let stderr = String::from_utf8_lossy(&removal.stderr);
                assert!(
                    stderr.contains("simulated rustup uninstall failure"),
                    "{request:?}: {removal:?}"
                );
                assert!(
                    stderr.contains("toolchain uninstall"),
                    "{request:?}: {removal:?}"
                );
                // The physical root and its compiler stay byte-for-byte intact.
                assert!(toolchain.exists(), "{request:?}");
                assert_eq!(
                    std::fs::read_to_string(toolchain.join("bin/rustc")).unwrap(),
                    "#!/bin/sh\nexit 0\n",
                    "{request:?}"
                );
                // Every ordinary registration sharing the root is retained.
                for name in &shared_names {
                    let marker = root.join("installs/rust").join(name);
                    assert!(
                        marker.join(".osdk-complete").is_file(),
                        "{request:?}: marker {name} was removed despite rustup failing"
                    );
                }
                // The other root and its marker, and both linked identities, stay.
                assert!(other_root.exists(), "{request:?}");
                assert!(other_marker.join(".osdk-complete").is_file(), "{request:?}");
                assert!(
                    root.join("installs/rust/local-dev/.osdk-linked").is_file(),
                    "{request:?}"
                );
                assert!(linked_sysroot.join("bin").is_dir(), "{request:?}");
                assert!(
                    root.join("installs/rust/dangling/.osdk-linked").is_file(),
                    "{request:?}"
                );

                let listed = run_isolated(root, &["list", "rust"]);
                assert!(listed.status.success(), "{request:?}: {listed:?}");
                let listing = String::from_utf8_lossy(&listed.stdout);
                for name in &shared_names {
                    assert!(listing.contains(name), "{request:?}: {listing}");
                }
                assert!(listing.contains("1.98.0"), "{request:?}: {listing}");
                assert!(listing.contains("local-dev"), "{request:?}: {listing}");
                assert!(listing.contains("dangling"), "{request:?}: {listing}");

                // The retained registrations still resolve to the untouched root.
                let query = run_isolated(root, &["where", "rust@stable-gnu"]);
                assert!(query.status.success(), "{request:?}: {query:?}");
                let surviving = run_isolated(root, &["where", "rust@1.98.0"]);
                assert!(surviving.status.success(), "{request:?}: {surviving:?}");
                continue;
            }

            assert!(removal.status.success(), "{request:?}: {removal:?}");
            // The physical root and every ordinary marker sharing it disappear.
            assert!(!toolchain.exists(), "{request:?}");
            for name in &shared_names {
                assert!(
                    !root.join("installs/rust").join(name).exists(),
                    "{request:?}: marker {name} survived"
                );
            }
            // The other root and its marker, and both linked identities, stay.
            assert!(other_root.exists(), "{request:?}");
            assert!(other_marker.join(".osdk-complete").is_file(), "{request:?}");
            assert!(
                root.join("installs/rust/local-dev/.osdk-linked").is_file(),
                "{request:?}"
            );
            assert!(linked_sysroot.join("bin").is_dir(), "{request:?}");
            assert!(
                root.join("installs/rust/dangling/.osdk-linked").is_file(),
                "{request:?}"
            );

            let listed = run_isolated(root, &["list", "rust"]);
            assert!(listed.status.success(), "{request:?}: {listed:?}");
            let listing = String::from_utf8_lossy(&listed.stdout);
            assert!(!listing.contains("stable-gnu"), "{request:?}: {listing}");
            assert!(
                !listing.contains(&format!("stable-{host}")),
                "{request:?}: {listing}"
            );
            assert!(listing.contains("1.98.0"), "{request:?}: {listing}");
            assert!(listing.contains("local-dev"), "{request:?}: {listing}");
            assert!(listing.contains("dangling"), "{request:?}: {listing}");

            let query = run_isolated(root, &["where", "rust@stable-gnu"]);
            assert!(!query.status.success(), "{request:?}: {query:?}");
            let surviving = run_isolated(root, &["where", "rust@1.98.0"]);
            assert!(surviving.status.success(), "{request:?}: {surviving:?}");
        }
    }
}

#[test]
fn where_rust_does_not_substitute_another_linked_name() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (name, missing) in [
        ("dev", "local-dev"),
        ("local-dev.1", "local-dev"),
        ("endor-dev", "vendor-dev"),
        ("1-dev", "v1-dev"),
        ("1.98.0-local.1", "1.98.0-local"),
    ] {
        let sysroot = root.join("sysroots").join(name);
        std::fs::create_dir_all(sysroot.join("bin")).unwrap();
        let marker = root.join("installs/rust").join(name);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), "").unwrap();
        std::fs::write(marker.join(".osdk-linked"), sysroot.to_str().unwrap()).unwrap();

        let installed = run_isolated(root, &["where", &format!("rust@{name}")]);
        assert!(installed.status.success(), "{name}: {installed:?}");
        let selector = format!("rust@{missing}");
        let output = run_isolated(root, &["where", &selector]);
        assert!(!output.status.success(), "{name}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(&format!("{selector} is not installed")),
            "{name}: {output:?}"
        );
    }
    for selector in ["v1.98.0-local.1", "v1.98"] {
        let output = run_isolated(root, &["where", &format!("rust@{selector}")]);
        assert!(!output.status.success(), "{selector}: {output:?}");
    }
    let ordinary = root.join("installs/rust/1.98.0");
    std::fs::create_dir_all(&ordinary).unwrap();
    std::fs::write(ordinary.join(".osdk-complete"), "").unwrap();
    std::fs::create_dir_all(root.join("data/rustup/toolchains/1.98.0")).unwrap();
    for selector in ["v1.98.0", "v1.98"] {
        let output = run_isolated(root, &["where", &format!("rust@{selector}")]);
        assert!(output.status.success(), "{selector}: {output:?}");
        assert_eq!(
            Path::new(String::from_utf8(output.stdout).unwrap().trim_end()),
            ordinary,
            "{selector}"
        );
    }
}

#[test]
fn uninstall_rust_does_not_substitute_another_linked_name() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let registered = "1.98.0-local.1";
    let sysroot = root.join("sysroots").join(registered);
    std::fs::create_dir_all(sysroot.join("bin")).unwrap();
    let marker = root.join("installs/rust").join(registered);
    std::fs::create_dir_all(&marker).unwrap();
    std::fs::write(marker.join(".osdk-complete"), "").unwrap();
    std::fs::write(marker.join(".osdk-linked"), sysroot.to_str().unwrap()).unwrap();

    let removal = run_isolated(root, &["--yes", "uninstall", "rust@1.98.0-local"]);
    assert!(!removal.status.success(), "{removal:?}");
    assert!(
        String::from_utf8_lossy(&removal.stderr)
            .contains("no installed rust version matches `1.98.0-local`"),
        "{removal:?}"
    );
    assert!(marker.join(".osdk-complete").is_file());
    assert!(marker.join(".osdk-linked").is_file());

    let residue = root.join("installs/rust/1.98.0-local");
    std::fs::create_dir_all(&residue).unwrap();
    std::fs::write(residue.join("partial-download"), "").unwrap();
    let cleanup = run_isolated(root, &["--yes", "uninstall", "rust@1.98.0-local"]);
    assert!(cleanup.status.success(), "{cleanup:?}");
    assert!(!residue.exists());
    assert!(marker.join(".osdk-complete").is_file());
    assert!(marker.join(".osdk-linked").is_file());
}

#[cfg(unix)]
#[test]
fn locked_npm_installs_independently_and_launcher_uses_managed_node() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"npm@11.5.2","engines":{"node":"20.0.0"}}"#,
    )
    .unwrap();

    let archive = temp.path().join("npm-11.5.2.tgz");
    {
        let file = std::fs::File::create(&archive).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (path, contents) in [
            (
                "package/bin/npm-cli.js",
                b"process.stdout.write('npm-managed\\n');\n".as_slice(),
            ),
            (
                "package/bin/npx-cli.js",
                b"process.stdout.write('npx-managed\\n');\n".as_slice(),
            ),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, contents).unwrap();
        }
        builder.finish().unwrap();
    }
    let checksum =
        osdk_core::pipeline::verify::hash_file(&archive, osdk_core::pipeline::HashAlgo::Sha256)
            .unwrap();
    let cached = temp
        .path()
        .join("cache/downloads/npm/11.5.2/npm-11.5.2.tgz");
    std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
    std::fs::copy(&archive, &cached).unwrap();
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            r#"schema = 1

[platforms.{platform}.tools.node]
request = "20.0.0"
version = "20.0.0"

[platforms.{platform}.tools.npm]
request = "11.5.2"
version = "11.5.2"

[platforms.{platform}.tools.npm.artifact]
url = "https://invalid.example/npm-11.5.2.tgz"
file_name = "npm-11.5.2.tgz"
checksum = "sha256:{checksum}"
"#,
            platform = platform_key(),
        ),
    )
    .unwrap();
    let node_bin = temp.path().join("installs/node/20.0.0/bin");
    std::fs::create_dir_all(&node_bin).unwrap();
    let node = node_bin.join("node");
    std::fs::write(
        &node,
        "#!/bin/sh\nprintf '%s\\n' \"$0\" > \"$OSDK_NODE_LOG\"\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(temp.path().join("installs/node/20.0.0/.osdk-complete"), b"").unwrap();

    let install = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(
        install.status.success(),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );
    let npm = temp.path().join("installs/npm/11.5.2/bin/npm");
    assert!(npm.is_file());
    assert!(std::fs::read_to_string(&npm).unwrap().contains("exec node"));

    let node_log = temp.path().join("node-used.log");
    let path_value = format!(
        "{}:{}",
        temp.path().join("installs/npm/11.5.2/bin").display(),
        node_bin.display()
    );
    let output = std::process::Command::new(&npm)
        .env_clear()
        .env("PATH", path_value)
        .env("OSDK_NODE_LOG", &node_log)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        std::fs::read_to_string(node_log).unwrap().trim(),
        node.display().to_string()
    );

    let uninstall = run_isolated(temp.path(), &["--yes", "uninstall", "npm@11.5.2"]);
    assert!(uninstall.status.success());
    assert!(!temp.path().join("installs/npm/11.5.2").exists());
    assert!(temp.path().join("installs/node/20.0.0").exists());
}

#[test]
fn rust_subcommand_without_managed_rustup_points_at_install() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(
        temp.path(),
        &["rust", "target", "list", "--toolchain", "stable"],
    );
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("osdk install rust"), "{err}");
    assert!(
        err.contains("never drives a rustup already on your PATH"),
        "{err}"
    );
}

/// `rust target add` downloads from the dist server, so the selected source has
/// to reach rustup as `RUSTUP_DIST_SERVER`. It previously did not: the pin was
/// only consulted by the install path, leaving `add` on whatever the ambient
/// environment held.
#[test]
fn rust_target_add_drives_the_selected_source_over_an_ambient_mirror() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // The recorder must be a runnable executable; where it cannot be built this
    // contract is unobservable rather than broken.
    if write_fake_rustup(temp.path(), &project, "stable").is_none() {
        return;
    }
    std::fs::create_dir_all(temp.path().join("data/rustup/toolchains/stable/bin")).unwrap();

    // An ambient mirror that must not win, mimicking a shell profile or CI.
    let ambient = [
        ("RUSTUP_DIST_SERVER", "https://ambient.example/rustup"),
        (
            "RUSTUP_UPDATE_ROOT",
            "https://ambient.example/rustup/rustup",
        ),
    ];

    let pinned = run_isolated_in_with_env(
        temp.path(),
        &project,
        &[
            "--source",
            "rsproxy",
            "rust",
            "target",
            "add",
            "x86_64-linux-android",
            "--toolchain",
            "stable",
        ],
        &ambient,
    );
    assert!(
        pinned.status.success(),
        "{}",
        String::from_utf8_lossy(&pinned.stderr)
    );

    let calls = std::fs::read_to_string(temp.path().join("rustup-calls.log")).unwrap();
    let add = calls
        .lines()
        .find(|line| line.contains("target add"))
        .expect("target add was never delegated to rustup");
    let fields: Vec<&str> = add.split('|').collect();
    assert_eq!(
        fields[2], "https://rsproxy.cn",
        "--source rsproxy must reach rustup as RUSTUP_DIST_SERVER: {add}"
    );
    assert_eq!(
        fields[3], "https://rsproxy.cn/rustup",
        "the source index must reach rustup as RUSTUP_UPDATE_ROOT: {add}"
    );
}

/// Local rust operations never download, so they must not inherit an ambient
/// mirror either: leaking one made the managed toolchain answer to a host osdk
/// had not selected.
#[test]
fn local_rust_operations_do_not_inherit_an_ambient_mirror() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // The recorder must be a runnable executable; where it cannot be built this
    // contract is unobservable rather than broken.
    if write_fake_rustup(temp.path(), &project, "stable").is_none() {
        return;
    }
    std::fs::create_dir_all(temp.path().join("data/rustup/toolchains/stable/bin")).unwrap();

    let output = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["rust", "target", "list", "--toolchain", "stable"],
        &[
            ("RUSTUP_DIST_SERVER", "https://ambient.example/rustup"),
            (
                "RUSTUP_UPDATE_ROOT",
                "https://ambient.example/rustup/rustup",
            ),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let calls = std::fs::read_to_string(temp.path().join("rustup-calls.log")).unwrap();
    for line in calls.lines() {
        let fields: Vec<&str> = line.split('|').collect();
        assert!(
            !fields[2].contains("ambient.example"),
            "ambient RUSTUP_DIST_SERVER leaked into managed rustup: {line}"
        );
        assert!(
            !fields[3].contains("ambient.example"),
            "ambient RUSTUP_UPDATE_ROOT leaked into managed rustup: {line}"
        );
    }
}

#[test]
fn source_pin_rust_notes_managed_scope_in_both_languages() {
    let temp = tempfile::tempdir().unwrap();
    let output = run_isolated(temp.path(), &["source", "pin", "rust", "rsproxy"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("pinned rust to source rsproxy"), "{stdout}");
    assert!(
        stdout.contains("applies only to Rust installed by osdk"),
        "{stdout}"
    );
    let config = std::fs::read_to_string(temp.path().join("config/config.toml")).unwrap();
    assert!(config.contains("pin = \"rsproxy\""), "{config}");

    let zh = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["source", "pin", "rust", "tuna"],
        &[("OSDK_LANG", "zh")],
    );
    assert!(
        zh.status.success(),
        "{}",
        String::from_utf8_lossy(&zh.stderr)
    );
    let zh_out = String::from_utf8_lossy(&zh.stdout);
    assert!(zh_out.contains("只对 osdk 安装的 Rust 生效"), "{zh_out}");
}

#[test]
fn where_explicit_selector_matches_installed_version_instead_of_active() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // The project pins java to the 26 install; this must not leak into the
    // answer for an explicit `where java@...` selector.
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\njava = \"26.0.2.1+1\"\n",
    )
    .unwrap();
    let trusted = [("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap())];
    let v21 = temp.path().join("installs/java/21.0.12.1+1");
    let v26 = temp.path().join("installs/java/26.0.2.1+1");
    for install in [&v21, &v26] {
        std::fs::create_dir_all(install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    }

    // A four-part Java PSU version is not valid semver and parses as a
    // prefix, but `where` must still locate the matching install.
    let four_part = run_isolated_in_with_env(
        temp.path(),
        &project,
        &["where", "java@21.0.12.1+1"],
        &trusted,
    );
    assert!(
        four_part.status.success(),
        "{}",
        String::from_utf8_lossy(&four_part.stderr)
    );
    assert_eq!(
        PathBuf::from(String::from_utf8(four_part.stdout).unwrap().trim()),
        v21
    );

    // A three-part selector reaches the four-part install via the same
    // semver-aware fallback used at install time.
    let same_core =
        run_isolated_in_with_env(temp.path(), &project, &["where", "java@21.0.12"], &trusted);
    assert!(
        same_core.status.success(),
        "{}",
        String::from_utf8_lossy(&same_core.stderr)
    );
    assert_eq!(
        PathBuf::from(String::from_utf8(same_core.stdout).unwrap().trim()),
        v21
    );

    // A plain numeric prefix selects among installed versions too.
    let prefix = run_isolated_in_with_env(temp.path(), &project, &["where", "java@21"], &trusted);
    assert!(
        prefix.status.success(),
        "{}",
        String::from_utf8_lossy(&prefix.stderr)
    );
    assert_eq!(
        PathBuf::from(String::from_utf8(prefix.stdout).unwrap().trim()),
        v21
    );

    // An explicit selector without an installed match fails clearly.
    let missing = run_isolated_in_with_env(temp.path(), &project, &["where", "java@17"], &trusted);
    assert!(!missing.status.success());
    let err = String::from_utf8_lossy(&missing.stderr);
    assert!(err.contains("java@17 is not installed"), "{err}");

    // A bare `where java` keeps active-version semantics and answers 26.
    let bare = run_isolated_in_with_env(temp.path(), &project, &["where", "java"], &trusted);
    assert!(
        bare.status.success(),
        "{}",
        String::from_utf8_lossy(&bare.stderr)
    );
    assert_eq!(
        PathBuf::from(String::from_utf8(bare.stdout).unwrap().trim()),
        v26
    );
}

#[test]
fn package_manager_field_auto_selects_exact_manager_and_node_in_lock() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"npm@11.5.2","engines":{"node":"20.0.0"}}"#,
    )
    .unwrap();
    let npm = temp.path().join("installs/npm/11.5.2");
    let node = temp.path().join("installs/node/20.0.0");
    for install in [&npm, &node] {
        std::fs::create_dir_all(install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    }
    let output = run_isolated_in(temp.path(), &project, &["--offline", "lock"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lock = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lock.contains(".tools.npm]"));
    assert!(lock.contains("request = \"11.5.2\""));
    assert!(lock.contains(".tools.node]"));
    assert!(lock.contains("request = \"20.0.0\""));
}

#[test]
fn package_manager_current_and_invalid_field_are_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"pnpm@9.15.0"}"#,
    )
    .unwrap();
    let current = run_isolated_in(temp.path(), &project, &["current", "pnpm"]);
    assert!(current.status.success());
    let stdout = String::from_utf8(current.stdout).unwrap();
    assert!(stdout.contains("pnpm 9.15.0"));
    assert!(stdout.contains("package.json"));

    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"pnpm@https://example.test/pnpm.tgz"}"#,
    )
    .unwrap();
    let invalid = run_isolated_in(temp.path(), &project, &["lock"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("exact semver"));
}

#[test]
fn prerelease_channel_lock_preserves_request_and_exact_version_offline() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            r#"schema = 1

[platforms.{platform}.tools.bun]
request = "canary"
version = "1.3.13-canary.20260425.1"
"#,
            platform = platform_key()
        ),
    )
    .unwrap();
    let install = temp.path().join("installs/bun/1.3.13-canary.20260425.1");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    let output = run_isolated_in(temp.path(), &project, &["--offline", "install"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lock = std::fs::read_to_string(project.join("osdk.lock")).unwrap();
    assert!(lock.contains("request = \"canary\""));
    assert!(lock.contains("version = \"1.3.13-canary.20260425.1\""));
}

#[cfg(unix)]
#[test]
fn explicit_npm_exec_places_independent_manager_before_managed_node() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let npm_bin = temp.path().join("installs/npm/11.5.2/bin");
    let node_bin = temp.path().join("installs/node/20.0.0/bin");
    std::fs::create_dir_all(&npm_bin).unwrap();
    std::fs::create_dir_all(&node_bin).unwrap();
    let npm = npm_bin.join("npm");
    std::fs::write(
        &npm,
        "#!/bin/sh\nprintf '%s\n' \"$PATH\"\ncommand -v node\n",
    )
    .unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let node = node_bin.join("node");
    std::fs::write(&node, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    for marker in [
        temp.path().join("installs/npm/11.5.2/.osdk-complete"),
        temp.path().join("installs/node/20.0.0/.osdk-complete"),
    ] {
        std::fs::write(marker, b"").unwrap();
    }

    let output = run_isolated(
        temp.path(),
        &[
            "--offline",
            "exec",
            "--tool",
            "npm@11.5.2",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let path = stdout
        .lines()
        .find(|line| line.starts_with(&npm_bin.display().to_string()))
        .unwrap();
    assert!(path.starts_with(&npm_bin.display().to_string()));
    assert!(stdout
        .lines()
        .any(|line| line == node.display().to_string()));
}

#[cfg(unix)]
#[test]
fn exec_runs_with_exact_managed_tool_environment() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let install = temp.path().join("installs/fake/1.0.0/bin");
    std::fs::create_dir_all(&install).unwrap();
    let executable = install.join("fake");
    std::fs::write(&executable, "#!/bin/sh\nprintf 'fake:%s\\n' \"$*\"\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(temp.path().join("installs/fake/1.0.0/.osdk-complete"), b"").unwrap();

    // The generic GitHub backend can represent arbitrary binaries but would
    // require metadata. Use node's fixed install layout for an exact, already
    // installed version and expose a temporary `node` executable instead.
    let node_bin = temp.path().join("installs/node/1.0.0/bin");
    std::fs::create_dir_all(&node_bin).unwrap();
    let node = node_bin.join("node");
    std::fs::write(&node, "#!/bin/sh\nprintf 'node:%s\\n' \"$*\"\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(temp.path().join("installs/node/1.0.0/.osdk-complete"), b"").unwrap();

    let output = run_isolated(
        temp.path(),
        &[
            "--offline",
            "exec",
            "--tool",
            "node@1.0.0",
            "--",
            "node",
            "hello",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("node:hello"));
}

fn managed_rust_with_personal_cargo_home(root: &Path) -> PathBuf {
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = '1.91.1'\n").unwrap();
    let cargo_home = root.join("personal-cargo");
    std::fs::create_dir(&cargo_home).unwrap();
    std::fs::write(
        cargo_home.join("config.toml"),
        "[source.crates-io]\nreplace-with = 'personal'\n[source.personal]\ndirectory = 'vendor'\n",
    )
    .unwrap();
    let marker = root.join("installs/rust/1.91.1");
    std::fs::create_dir_all(&marker).unwrap();
    std::fs::write(marker.join(".osdk-complete"), b"").unwrap();
    let toolchain = root.join("data/rustup/toolchains/1.91.1/bin");
    std::fs::create_dir_all(&toolchain).unwrap();
    for name in ["cargo", "rustc"] {
        let executable = toolchain.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(executable, b"fixture").unwrap();
    }
    cargo_home
}

#[test]
fn exec_with_managed_rust_preserves_explicit_cargo_registry_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cargo_home = managed_rust_with_personal_cargo_home(root);
    let binary = osdk();
    let output = run_isolated_in_with_env(
        root,
        root,
        &[
            "exec",
            "--tool",
            "rust@1.91.1",
            "--",
            binary.to_str().unwrap(),
            "--offline",
            "list-remote",
            "cargo:fixture-tool",
        ],
        &[("CARGO_HOME", cargo_home.to_str().unwrap())],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("Cargo replacement requires a direct registry"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn exec_with_managed_rust_preserves_cargo_home_through_an_interactive_hook() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cargo_home = managed_rust_with_personal_cargo_home(root);
    let project = root.join("osdk.toml");
    std::fs::write(&project, "[tools]\nrust = '1.91.1'\n").unwrap();
    let rc = root.join("bashrc");
    std::fs::write(
        &rc,
        r#"eval "$("$FIXTURE_OSDK" hook-env --shell bash)"
[[ ",$OSDK_MANAGED_ENV," == *,CARGO_HOME,* ]] || exit 91
[[ "$CARGO_HOME" == "$OSDK_CACHE_DIR/pkg/cargo" ]] || exit 92
[[ "$OSDK_ORIG_CARGO_HOME" == "$FIXTURE_CARGO_HOME" ]] || exit 93
[[ "$OSDK_ORIG_CARGO_HOME_PRESENT" == 1 && "$OSDK_ORIG_CARGO_HOME_SET" == 1 ]] || exit 94
"#,
    )
    .unwrap();
    let binary = osdk();
    let output = run_isolated_in_with_env(
        root,
        root,
        &[
            "exec",
            "--tool",
            "rust@1.91.1",
            "--",
            "/bin/bash",
            "--noprofile",
            "--rcfile",
            rc.to_str().unwrap(),
            "-ic",
            r#""$FIXTURE_OSDK" use cargo:fixture-tool@1.2.3"#,
        ],
        &[
            ("CARGO_HOME", cargo_home.to_str().unwrap()),
            ("FIXTURE_CARGO_HOME", cargo_home.to_str().unwrap()),
            ("FIXTURE_OSDK", binary.to_str().unwrap()),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
            ("HTTPS_PROXY", "http://127.0.0.1:1"),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("Cargo replacement requires a direct registry"),
        "{:?}: {stderr}",
        output.status
    );
}

#[cfg(unix)]
#[test]
fn env_with_managed_rust_preserves_cargo_registry_without_hook_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cargo_home = managed_rust_with_personal_cargo_home(root);
    let binary = osdk();
    for format in ["json", "dotenv", "bash", "zsh", "fish", "powershell"] {
        let output = run_isolated_in_with_env(
            root,
            root,
            &["env", "--format", format],
            &[("CARGO_HOME", cargo_home.to_str().unwrap())],
        );
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.contains("OSDK_ORIG_CARGO_HOME"),
            "{format}: {stdout}"
        );
        assert!(!stdout.contains("OSDK_ORIG_CARGO_HOME_SET"), "{stdout}");
        assert!(!stdout.contains("OSDK_MANAGED_ENV"), "{stdout}");
    }
    let mut child = Command::new("/bin/bash");
    child
        .current_dir(root)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("OSDK_DATA_DIR", root.join("data"))
        .env("OSDK_CONFIG_DIR", root.join("config"))
        .env("OSDK_CACHE_DIR", root.join("cache"))
        .env("OSDK_INSTALL_DIR", root.join("installs"))
        .env("OSDK_STORE_DIR", root.join("store"))
        .env("CARGO_HOME", &cargo_home)
        .env("FIXTURE_CARGO_HOME", &cargo_home)
        .env("FIXTURE_OSDK", &binary)
        .args([
            "--noprofile",
            "--norc",
            "-c",
            r#"eval "$("$FIXTURE_OSDK" env --format bash)"
[[ "$OSDK_ORIG_CARGO_HOME" == "$FIXTURE_CARGO_HOME" ]] || exit 93
[[ -z "${OSDK_ORIG_CARGO_HOME_SET+x}" ]] || exit 94
"$FIXTURE_OSDK" use cargo:fixture-tool@1.2.3"#,
        ]);
    let output = run_with_timeout(child, ISOLATED_COMMAND_TIMEOUT);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("Cargo replacement requires a direct registry"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn exec_uses_versioned_manager_native_caches_and_preserves_overrides() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let node_bin = temp.path().join("installs/node/20.0.0/bin");
    std::fs::create_dir_all(&node_bin).unwrap();
    std::fs::write(node_bin.join("node"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(
        node_bin.join("node"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(temp.path().join("installs/node/20.0.0/.osdk-complete"), b"").unwrap();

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
        let install = temp.path().join(format!("installs/{manager}/{version}"));
        let executable = install.join(relative_executable);
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s\n' \"{shell_value}\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();

        let request = format!("{manager}@{version}");
        let output = run_isolated(
            temp.path(),
            &[
                "--offline",
                "exec",
                "--tool",
                &request,
                "--tool",
                "node@20.0.0",
                "--",
                manager,
            ],
        );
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
                    // Global install locations are controlled state; only the
                    // native package caches live below cache/pkg.
                    temp.path()
                        .join("data/global")
                        .join(part)
                        .display()
                        .to_string()
                } else {
                    temp.path()
                        .join("cache/pkg")
                        .join(part)
                        .display()
                        .to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("|");
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line == expected),
            "{manager}@{version} did not receive {expected}: {}",
            String::from_utf8_lossy(&output.stdout)
        );

        let custom = format!("/custom/{manager}-{version}");
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &[
                "--offline",
                "exec",
                "--tool",
                &request,
                "--tool",
                "node@20.0.0",
                "--",
                manager,
            ],
            &[(override_key, &custom)],
        );
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&custom),
            "{manager}@{version} did not preserve {override_key}: {}",
            String::from_utf8_lossy(&output.stdout)
        );

        let global_key = match manager {
            "pnpm" => Some("PNPM_HOME"),
            "yarn" => Some("YARN_GLOBAL_FOLDER"),
            _ => None,
        };
        if let Some(global_key) = global_key {
            let output = run_isolated_in_with_env(
                temp.path(),
                temp.path(),
                &[
                    "--offline",
                    "exec",
                    "--tool",
                    &request,
                    "--tool",
                    "node@20.0.0",
                    "--",
                    manager,
                ],
                &[(global_key, "/custom/global-home")],
            );
            assert!(output.status.success());
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.lines().any(|line| line == expected),
                "{manager}@{version} did not use controlled {global_key}: {stdout}"
            );
            assert!(
                !stdout.contains("/custom/global-home"),
                "{manager}@{version} preserved external {global_key}: {stdout}"
            );
        }
    }
}

/// A JVM tool receives the JDK its directory selects, and osdk's own stale
/// export never stands in for the user's choice.
///
/// `kotlin` ships a compiler that runs on a JVM but bundles no `java`, so `exec`
/// fills in a JDK. It used to stand aside whenever `JAVA_HOME` was set at all,
/// which conflated two opposite cases: a value the user chose, and a value osdk
/// itself exported for whichever directory the last shell prompt saw. The second
/// let a JDK from one project silently drive a build in another.
#[test]
fn exec_recomputes_a_stale_managed_java_home_but_keeps_the_users_own() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // The project pins the older JDK; the newer one is merely installed, and is
    // what a previous activation elsewhere would have exported.
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\njava = \"21.0.2+13\"\nkotlin = \"2.4.10\"\n",
    )
    .unwrap();
    for version in ["21.0.2+13", "26.0.1+9"] {
        let home = temp.path().join(format!("installs/java/{version}/bin"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            temp.path()
                .join(format!("installs/java/{version}/.osdk-complete")),
            b"",
        )
        .unwrap();
    }
    let java_install = |version: &str| {
        temp.path()
            .join("installs")
            .join("java")
            .join(version)
            .display()
            .to_string()
    };
    let selected = java_install("21.0.2+13");
    let user_choice = java_install("26.0.1+9");

    let tools = temp.path().join("installs/kotlin/2.4.10/bin");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(
        temp.path().join("installs/kotlin/2.4.10/.osdk-complete"),
        b"",
    )
    .unwrap();
    // The reporter must be a runnable executable; where it cannot be built this
    // contract is unobservable rather than broken.
    let Some(reporter) = write_java_home_reporter(&tools) else {
        return;
    };

    let run = |env: &[(&str, &str)]| {
        let output = run_isolated_in_with_env(
            temp.path(),
            &project,
            &[
                "--offline",
                "exec",
                "--tool",
                "kotlin@2.4.10",
                "--",
                &reporter,
            ],
            env,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.contains("JAVA_HOME="),
            "the stand-in JVM tool did not run, so this proves nothing: {stdout}"
        );
        stdout
    };

    // Nothing set: the directory's own pin is used.
    let unset = run(&[]);
    assert!(
        unset.contains(&selected),
        "an unset JAVA_HOME did not get the pinned JDK; got: {unset}"
    );

    // Set, and claimed by OSDK_MANAGED_ENV: osdk's own leftover output. It
    // describes some other directory, so it must be recomputed. This is the
    // assertion the defect trips.
    let stale = run(&[
        ("JAVA_HOME", user_choice.as_str()),
        ("OSDK_MANAGED_ENV", "GOROOT,JAVA_HOME,CARGO_HOME"),
    ]);
    assert!(
        stale.contains(&selected),
        "a stale osdk-exported JAVA_HOME overrode the project pin: {stale}"
    );

    // Set with no managed marker: the user's own choice, which survives.
    let owned = run(&[("JAVA_HOME", user_choice.as_str())]);
    assert!(
        owned.contains(&user_choice),
        "a user-set JAVA_HOME was overwritten: {owned}"
    );

    // Managed, but managing other variables: still the user's JAVA_HOME.
    let other = run(&[
        ("JAVA_HOME", user_choice.as_str()),
        ("OSDK_MANAGED_ENV", "GOROOT,CARGO_HOME"),
    ]);
    assert!(
        other.contains(&user_choice),
        "a user-set JAVA_HOME was overwritten inside an activated shell: {other}"
    );
}

/// A stand-in JVM tool that prints the `JAVA_HOME` it was launched with.
///
/// Returns the command name `exec` should be given.
///
/// Windows needs a real executable: the isolated harness clears `PATH` and sets
/// no `ComSpec`, so a `.cmd` cannot be started at all -- and it fails *quietly*,
/// with `exec` reporting success and producing no output, which would read as
/// "the JDK was wrong" rather than "the fixture never ran". Compiled with the
/// rustc already running the tests, as the fake rustup fixture does.
///
/// `None` means this environment cannot build that executable at all (see
/// [`compile_windows_fixture`]); the caller skips instead of failing.
#[cfg(windows)]
fn write_java_home_reporter(dir: &Path) -> Option<String> {
    let source = dir.join("java-home-reporter.rs");
    std::fs::write(
        &source,
        r#"
fn main() {
    println!(
        "JAVA_HOME={}",
        std::env::var("JAVA_HOME").unwrap_or_else(|_| "unset".to_string())
    );
}
"#,
    )
    .unwrap();
    if !compile_windows_fixture(&source, &dir.join("kotlinc.exe"), "java_home_reporter") {
        return None;
    }
    std::fs::remove_file(&source).unwrap();
    Some("kotlinc".to_string())
}

/// Always `Some` off Windows: a shell script needs no compiler. The `Option`
/// exists only so both platforms present one signature to the call sites.
#[cfg(not(windows))]
fn write_java_home_reporter(dir: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("kotlinc");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf 'JAVA_HOME=%s\\n' \"${JAVA_HOME-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    Some("kotlinc".to_string())
}

#[cfg(unix)]
#[test]
fn node_only_exec_provides_cache_for_bundled_npm() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let node_bin = temp.path().join("installs/node/20.0.0/bin");
    std::fs::create_dir_all(&node_bin).unwrap();
    let npm = node_bin.join("npm");
    std::fs::write(
        &npm,
        "#!/bin/sh\nprintf '%s\n' \"${npm_config_cache-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(temp.path().join("installs/node/20.0.0/.osdk-complete"), b"").unwrap();

    let output = run_isolated(
        temp.path(),
        &["--offline", "exec", "--tool", "node@20.0.0", "--", "npm"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let expected = temp.path().join("cache/pkg/npm").display().to_string();
    assert!(stdout.lines().any(|line| line == expected));
}

/// The shim directory serves every project, so one project's exclusion must not
/// delete the command another one runs.
#[cfg(unix)]
#[test]
fn a_projects_shim_exclusion_leaves_the_command_for_the_others() {
    const EXCLUSION: &str = "[settings.shims.tools.node]\nexclude = ['corepack']\n";
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), EXCLUSION).unwrap();
    write_fixture_node(root);
    write_executable(
        &root.join("installs/node/1.0.0/bin/corepack"),
        "#!/bin/sh\nexit 0\n",
    );
    let shim = root.join("bin/osdk-shim");
    write_executable(&shim, "#!/bin/sh\nexit 0\n");
    std::fs::create_dir_all(root.join("data/bin")).unwrap();
    std::os::unix::fs::symlink(&shim, root.join("data/bin/osdk-shim")).unwrap();
    let reshim = |directory: &Path| {
        let output = run_isolated_in_with_env(
            root,
            directory,
            &["reshim"],
            &[
                ("PATH", root.join("bin").to_str().unwrap()),
                ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let command = root.join("data/shims/corepack");
    reshim(root);
    assert!(command.exists());
    reshim(&project);
    assert!(command.exists());

    // Excluded at user level too, nothing expects it any more.
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/config.toml"), EXCLUSION).unwrap();
    reshim(&project);
    assert!(!command.exists());
}

/// `exec --tool node@X` keeps that Node authoritative for `node`, yet lets a
/// shared npm command win over the legacy copy left inside its directory.
#[cfg(unix)]
#[test]
fn node_exec_prefers_shared_npm_commands_over_legacy_node_launchers() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // This exercises child lookup. Exclude the optional runtime command from
    // shim publication so the separate duplicate-shim check permits exec.
    std::fs::write(
        root.join("osdk.toml"),
        "[settings.shims.tools.node]\nexclude = ['corepack']\n",
    )
    .unwrap();
    let write = |path: &Path, body: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let node_bin = root.join("installs/node/20.0.0/bin");
    write(&node_bin.join("node"), "#!/bin/sh\nif [ \"$1\" = --version ]; then echo SELECTED_NODE; else exec /bin/sh \"$@\"; fi\n");
    write(
        &node_bin.join("corepack"),
        "#!/bin/sh\necho SELECTED_COREPACK\n",
    );
    write(&node_bin.join("probe-cmd"), "#!/bin/sh\necho LEGACY\n");
    std::fs::write(root.join("installs/node/20.0.0/.osdk-complete"), b"").unwrap();
    let shared = root.join("data/global/npm/bin");
    write(
        &shared.join("probe-cmd"),
        "#!/usr/bin/env node\necho SHARED\n",
    );
    let probe = "printf '%s|%s|%s|%s\\n' \"$(node --version)\" \"$(corepack)\" \"$(command -v probe-cmd)\" \"$(probe-cmd)\"";
    let run = || {
        let output = run_isolated(
            root,
            &[
                "--offline",
                "exec",
                "--tool",
                "node@20.0.0",
                "--",
                "/bin/sh",
                "-c",
                probe,
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        stdout.lines().last().unwrap_or_default().to_string()
    };
    let expected = format!(
        "SELECTED_NODE|SELECTED_COREPACK|{}|SHARED",
        shared.join("probe-cmd").display()
    );
    assert_eq!(run(), expected);
    write(&shared.join("corepack"), "#!/bin/sh\necho WRONG_COREPACK\n");
    assert_eq!(run(), expected);
}

#[cfg(unix)]
fn write_fake_registry_manager(
    root: &Path,
    manager: &str,
    version: &str,
    alias: &str,
    script: &str,
) {
    use std::os::unix::fs::PermissionsExt;

    let relative = match manager {
        "npm" | "yarn" => format!("bin/{alias}"),
        "bun" => format!("bin/{alias}"),
        "pnpm" => format!("bin/{alias}"),
        "deno" => alias.to_string(),
        other => panic!("unsupported fixture manager {other}"),
    };
    let install = root.join(format!("installs/{manager}/{version}"));
    let executable = install.join(relative);
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::write(&executable, script).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();

    if matches!(manager, "npm" | "pnpm" | "yarn") {
        let node_install = root.join("installs/node/20.0.0");
        let node = node_install.join("bin/node");
        std::fs::create_dir_all(node.parent().unwrap()).unwrap();
        std::fs::write(&node, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(node_install.join(".osdk-complete"), b"").unwrap();
    }
}

#[cfg(unix)]
fn registry_fixture(requests: usize, healthy: bool) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for _ in 0..requests {
            let mut stream = accept_fixture_connection(&listener, "dependency registry fixture");
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /-/ping "), "{request}");
            let lowercase = request.to_ascii_lowercase();
            assert!(!lowercase.contains("authorization:"), "{request}");
            assert!(!lowercase.contains("cookie:"), "{request}");
            if healthy {
                let body = r#"{}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            } else {
                stream
                    .write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            }
        }
    });
    (format!("http://{address}/"), server)
}

#[cfg(not(windows))]
fn unused_loopback_registry() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}/")
}

/// Write an npm registry config, optionally pinning `[sources] mode`.
///
/// `mode = "env"` is the setting under which an explicit registry environment
/// variable is obeyed verbatim and no probing happens at all.
#[cfg(not(windows))]
fn write_registry_config_with_sources(root: &Path, urls: &[&str], mode: Option<&str>) {
    let directory = root.join("config");
    std::fs::create_dir_all(&directory).unwrap();
    let urls = urls
        .iter()
        .map(|url| format!("\"{url}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let sources = match mode {
        Some(mode) => format!("[sources]\nmode = \"{mode}\"\n\n"),
        None => String::new(),
    };
    std::fs::write(
        directory.join("config.toml"),
        format!("{sources}[registries.npm]\nurls = [{urls}]\nprobe_timeout_ms = 500\n"),
    )
    .unwrap();
}

/// The common case: registry urls with whatever source mode is the default.
#[cfg(not(windows))]
fn write_registry_config(root: &Path, urls: &[&str]) {
    write_registry_config_with_sources(root, urls, None);
}

#[cfg(unix)]
#[test]
fn auth_only_global_use_keeps_credentials_out_of_both_installers() {
    for manager in ["npm", "pnpm"] {
        let temp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for expected in ["/-/ping", "/@fixture/cli"] {
                let mut stream = accept_fixture_connection(&listener, "anonymous global fixture");
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    assert_eq!(stream.read(&mut byte).unwrap(), 1);
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(
                    request.starts_with(&format!("GET {expected} ")),
                    "{request}"
                );
                assert!(!request.to_ascii_lowercase().contains("authorization:"));
                assert!(!request.contains("secret"));
                let body = if expected == "/-/ping" {
                    "{}"
                } else {
                    r#"{"dist-tags":{"latest":"1.2.3"},"versions":{"1.2.3":{}}}"#
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
        });
        std::fs::create_dir_all(temp.path().join("config")).unwrap();
        std::fs::create_dir_all(temp.path().join("home")).unwrap();
        let npmrc = "//registry.npmjs.org/:_authToken=fixture-file-secret\n";
        std::fs::write(temp.path().join("home/.npmrc"), npmrc).unwrap();
        std::fs::write(
            temp.path().join("config/config.toml"),
            format!(
                r#"
[tools]
node = "20.0.0"
{manager} = "10.0.0"
[sources]
selection = "ordered"
[sources."npm:@fixture/cli"]
pin = "fixture"
disable = ["npmmirror", "npm"]
[[sources."npm:@fixture/cli".custom]]
id = "fixture"
kind = "custom"
index_url = {endpoint:?}
download_url = {endpoint:?}
[registries.npm]
urls = [{endpoint:?}]
probe_timeout_ms = 500
"#
            ),
        )
        .unwrap();
        let marker = temp.path().join("installer-isolated");
        let script = format!(
            r#"#!/bin/sh
set -eu
test -z "${{NPM_TOKEN-}}"
test -z "${{NODE_AUTH_TOKEN-}}"
test -z "${{NPM_CONFIG__AUTH-}}"
test ! -s "$npm_config_userconfig"
test ! -s "$npm_config_globalconfig"
test ! -e "$HOME/.npmrc"
test "$npm_config_registry" = '{endpoint}'
case "$*" in *--ignore-scripts*) ;; *) exit 41 ;; esac
printf isolated > '{marker}'
if test '{manager}' = npm; then
  package="$PWD/lib/node_modules/@fixture/cli"
else
  test "$pnpm_config_registry" = '{endpoint}'
  package="$PWD/pnpm-global/5/node_modules/@fixture/cli"
fi
mkdir -p "$package" "$PWD/bin"
printf '%s' '{{"name":"@fixture/cli","version":"1.2.3","bin":{{"fixture-cli":"cli.js"}}}}' > "$package/package.json"
printf '#!/bin/sh\nexit 0\n' > "$package/cli.js"
chmod +x "$package/cli.js"
ln -s "$package/cli.js" "$PWD/bin/fixture-cli"
if test '{manager}' = pnpm; then
  printf 'lockfileVersion: 9.0\nimporters: {{}}\n' > "$PWD/pnpm-global/5/pnpm-lock.yaml"
fi
"#,
            marker = marker.display()
        );
        write_fake_registry_manager(temp.path(), manager, "10.0.0", manager, &script);
        let option = format!("installer={manager}");
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &["use", "-g", "npm:@fixture/cli@=1.2.3", "-o", &option],
            &[
                ("NPM_TOKEN", "fixture-env-secret"),
                ("NODE_AUTH_TOKEN", "fixture-node-secret"),
                ("NPM_CONFIG__AUTH", "fixture-basic-secret"),
                ("PATH", "/usr/bin:/bin"),
            ],
        );
        assert!(
            output.status.success(),
            "{manager}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.join().unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "isolated");
        assert_eq!(
            std::fs::read_to_string(temp.path().join("home/.npmrc")).unwrap(),
            npmrc
        );
        // Inspect the published installation, including its receipt/lock/config,
        // rather than accepting only a successful child exit.
        let manifests = walkdir::WalkDir::new(temp.path().join("installs/npm-global"))
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() == ".osdk-install.json")
            .collect::<Vec<_>>();
        assert_eq!(manifests.len(), 1, "{manager}");
        for entry in walkdir::WalkDir::new(temp.path())
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.file_type().is_file() && entry.path() != temp.path().join("home/.npmrc") {
                let bytes = std::fs::read(entry.path()).unwrap();
                let text = String::from_utf8_lossy(&bytes);
                for secret in [
                    "fixture-file-secret",
                    "fixture-env-secret",
                    "fixture-node-secret",
                    "fixture-basic-secret",
                ] {
                    assert!(
                        !text.contains(secret),
                        "credential persisted at {}",
                        entry.path().display()
                    );
                }
            }
        }
    }
}

/// A company registry in ~/.npmrc: the isolated global install is pointed at it
/// (not refused, not swapped for the configured public mirror) and carries none
/// of the credentials the user keeps for it.
#[cfg(unix)]
#[test]
fn private_native_registry_global_use_installs_from_it_without_credentials() {
    for manager in ["npm", "pnpm"] {
        let temp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = format!("http://{address}/");
        let server = std::thread::spawn(move || {
            // Version metadata for the pinned fixture source; no mirror probe.
            let mut stream = accept_fixture_connection(&listener, "private registry fixture");
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                assert_eq!(stream.read(&mut byte).unwrap(), 1);
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /@fixture/cli "), "{request}");
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            let body = r#"{"dist-tags":{"latest":"1.2.3"},"versions":{"1.2.3":{}}}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        std::fs::create_dir_all(temp.path().join("config")).unwrap();
        std::fs::create_dir_all(temp.path().join("home")).unwrap();
        let npmrc =
            format!("registry={endpoint}\n//{address}/:_authToken=fixture-private-secret\n");
        std::fs::write(temp.path().join("home/.npmrc"), &npmrc).unwrap();
        // A configured mirror that must not be chosen over the user's registry.
        std::fs::write(
            temp.path().join("config/config.toml"),
            format!(
                r#"
[tools]
node = "20.0.0"
{manager} = "10.0.0"
[sources]
selection = "ordered"
[sources."npm:@fixture/cli"]
pin = "fixture"
disable = ["npmmirror", "npm"]
[[sources."npm:@fixture/cli".custom]]
id = "fixture"
kind = "custom"
index_url = {endpoint:?}
download_url = {endpoint:?}
[registries.npm]
urls = ["http://127.0.0.1:9/"]
probe_timeout_ms = 500
"#
            ),
        )
        .unwrap();
        let marker = temp.path().join("installer-private");
        let script = format!(
            r#"#!/bin/sh
set -eu
test ! -s "$npm_config_userconfig"
test ! -e "$HOME/.npmrc"
test "$npm_config_registry" = '{endpoint}'
printf private > '{marker}'
if test '{manager}' = npm; then
  package="$PWD/lib/node_modules/@fixture/cli"
else
  test "$pnpm_config_registry" = '{endpoint}'
  package="$PWD/pnpm-global/5/node_modules/@fixture/cli"
fi
mkdir -p "$package" "$PWD/bin"
printf '%s' '{{"name":"@fixture/cli","version":"1.2.3","bin":{{"fixture-cli":"cli.js"}}}}' > "$package/package.json"
printf '#!/bin/sh\nexit 0\n' > "$package/cli.js"
chmod +x "$package/cli.js"
ln -s "$package/cli.js" "$PWD/bin/fixture-cli"
if test '{manager}' = pnpm; then
  printf 'lockfileVersion: 9.0\nimporters: {{}}\n' > "$PWD/pnpm-global/5/pnpm-lock.yaml"
fi
"#,
            marker = marker.display()
        );
        write_fake_registry_manager(temp.path(), manager, "10.0.0", manager, &script);
        let option = format!("installer={manager}");
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &["use", "-g", "npm:@fixture/cli@=1.2.3", "-o", &option],
            &[("PATH", "/usr/bin:/bin")],
        );
        assert!(
            output.status.success(),
            "{manager}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.join().unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "private");
        assert_eq!(
            std::fs::read_to_string(temp.path().join("home/.npmrc")).unwrap(),
            npmrc
        );
        for entry in walkdir::WalkDir::new(temp.path())
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.file_type().is_file() && entry.path() != temp.path().join("home/.npmrc") {
                let text =
                    String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap()).into_owned();
                assert!(
                    !text.contains("fixture-private-secret"),
                    "credential persisted at {}",
                    entry.path().display()
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn unsafe_native_policy_fails_before_public_metadata_probe_or_installer_spawn() {
    for installer in ["npm", "pnpm"] {
        for native_policy in ["tls-env", "scoped-npmrc"] {
            let temporary = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}/", listener.local_addr().unwrap());
            std::fs::create_dir_all(temporary.path().join("config")).unwrap();
            std::fs::write(
                temporary.path().join("config/config.toml"),
                format!(
                    r#"[sources]
selection = "ordered"

[sources."npm:fixture-cli"]
disable = ["npmmirror", "npm"]

[[sources."npm:fixture-cli".custom]]
id = "public-fixture"
kind = "custom"
index_url = {endpoint:?}
download_url = {endpoint:?}

[registries.npm]
urls = [{endpoint:?}]
probe_timeout_ms = 500
"#
                ),
            )
            .unwrap();

            if native_policy == "scoped-npmrc" {
                std::fs::create_dir_all(temporary.path().join("home")).unwrap();
                std::fs::write(
                    temporary.path().join("home/.npmrc"),
                    "@corp:registry=https://packages.corp.invalid/\n",
                )
                .unwrap();
            }
            let marker = temporary
                .path()
                .join(format!("{installer}-{native_policy}-spawned"));
            let marker_value = marker.display().to_string();
            let mut environment = Vec::new();
            if native_policy == "tls-env" {
                environment.push((
                    "NPM_CONFIG_CAFILE".to_string(),
                    "must-not-appear-in-errors".to_string(),
                ));
            }
            write_fake_registry_manager(
                temporary.path(),
                installer,
                "10.0.0",
                installer,
                "#!/bin/sh\nprintf ran > \"$OSDK_TEST_MARKER\"\n",
            );
            environment.push(("OSDK_TEST_MARKER".into(), marker_value));
            let environment = environment
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect::<Vec<_>>();
            let installer_option = format!("installer={installer}");
            let output = run_isolated_in_with_env(
                temporary.path(),
                temporary.path(),
                &[
                    "use",
                    "--global",
                    "npm:fixture-cli",
                    "-o",
                    &installer_option,
                ],
                &environment,
            );

            assert!(
                !output.status.success(),
                "{installer} unexpectedly succeeded"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("cannot safely isolate global"),
                "{installer}: {stderr}"
            );
            let expected_reason = if native_policy == "tls-env" {
                "NPM_CONFIG_CAFILE"
            } else {
                "a scoped registry is configured"
            };
            assert!(stderr.contains(expected_reason), "{installer}: {stderr}");
            // The refusal says how to choose the registry for global installs instead.
            assert!(
                stderr.contains("[registries.npm] default"),
                "{installer}: {stderr}"
            );
            assert!(
                !stderr.contains("must-not-appear-in-errors"),
                "{installer}: {stderr}"
            );
            assert!(
                listener.accept().is_err(),
                "{installer} contacted a public metadata or registry endpoint"
            );
            assert!(!marker.exists(), "{installer} spawned its installer/helper");
            assert!(!temporary.path().join("installs/npm-global").exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn project_npm_use_runs_managed_native_installer_once_and_publishes_metadata() {
    for (manager, lock_name, lock_contents, manifest, expected_args) in [
        (
            "npm",
            "package-lock.json",
            r#"{"lockfileVersion":3}"#,
            r#"{"packageManager":"npm@10.0.0","dependencies":{"fixture-cli":"^1"}}"#,
            "install --save-prod --ignore-scripts fixture-cli@1.2.3",
        ),
        (
            "pnpm",
            "pnpm-lock.yaml",
            "lockfileVersion: 9.0\n",
            r#"{"packageManager":"pnpm@10.0.0","devDependencies":{"fixture-cli":"^1"}}"#,
            "add -D --ignore-scripts fixture-cli@1.2.3",
        ),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        let nested = project.join("src");
        let project_bin = project.join("node_modules/.bin");
        std::fs::create_dir_all(&project_bin).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(project.join("package.json"), manifest).unwrap();
        std::fs::create_dir_all(temporary.path().join("config")).unwrap();
        std::fs::write(
            temporary.path().join("config/config.toml"),
            "[sources]\nselection = \"ordered\"\n[tools]\nnode = \"20.0.0\"\n",
        )
        .unwrap();

        let marker = temporary.path().join(format!("{manager}.calls"));
        let native_lock = project.join(lock_name);
        let installed_bin = project_bin.join("fixture-cli");
        let installed_package = project.join("node_modules/fixture-cli");
        std::fs::create_dir_all(&installed_package).unwrap();
        std::fs::write(
            installed_package.join("package.json"),
            r#"{"name":"fixture-cli","version":"1.2.3","bin":{"fixture-cli":"cli.js"}}"#,
        )
        .unwrap();
        std::fs::write(installed_package.join("cli.js"), "fixture\n").unwrap();
        std::os::unix::fs::symlink(
            installed_package.join("cli.js"),
            project_bin.join("fixture-cli"),
        )
        .unwrap();
        write_fake_registry_manager(
            temporary.path(),
            manager,
            "10.0.0",
            manager,
            r#"#!/bin/sh
printf 'call\n' >> "$OSDK_TEST_MARKER"
printf 'args=%s\n' "$*" >> "$OSDK_TEST_MARKER"
printf 'path=%s\n' "$PATH" >> "$OSDK_TEST_MARKER"
printf '%s' "$OSDK_TEST_LOCK_CONTENTS" > "$OSDK_TEST_LOCK"
"#,
        );
        let marker_value = marker.display().to_string();
        let lock_value = native_lock.display().to_string();
        let bin_value = installed_bin.display().to_string();
        let installer = format!("installer={manager}");
        let registry_key = if manager == "pnpm" {
            "pnpm_config_registry"
        } else {
            "npm_config_registry"
        };
        let output = run_isolated_in_with_env(
            temporary.path(),
            &nested,
            &["use", "npm:fixture-cli@1.2.3", "-o", &installer],
            &[
                ("OSDK_TEST_MARKER", marker_value.as_str()),
                ("OSDK_TEST_LOCK", lock_value.as_str()),
                ("OSDK_TEST_LOCK_CONTENTS", lock_contents),
                ("OSDK_TEST_BIN", bin_value.as_str()),
                (registry_key, "https://registry.example.test/"),
                ("OSDK_SOURCE_MODE", "env"),
            ],
        );
        assert!(
            output.status.success(),
            "{manager}: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let calls = std::fs::read_to_string(&marker).unwrap();
        let lines = calls.lines().collect::<Vec<_>>();
        assert_eq!(
            lines.iter().filter(|line| **line == "call").count(),
            1,
            "{manager} launched more than once: {calls}"
        );
        assert_eq!(lines[1], format!("args={expected_args}"));
        let manager_bin = if manager == "npm" {
            temporary.path().join("installs/npm/10.0.0/bin")
        } else {
            temporary.path().join("installs/pnpm/10.0.0/bin")
        };
        let expected_path = std::env::join_paths([
            manager_bin,
            temporary.path().join("installs/node/20.0.0/bin"),
        ])
        .unwrap()
        .to_string_lossy()
        .into_owned();
        assert_eq!(lines[2], format!("path={expected_path}"));

        let config_path = project.join("osdk.toml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        assert!(config.contains("node = \"20.0.0\""), "{config}");
        assert!(config.contains("\"npm:fixture-cli\" = {"), "{config}");
        assert!(config.contains("version = \"1.2.3\""), "{config}");
        assert!(
            config.contains(&format!("installer = \"{manager}\"")),
            "{config}"
        );
        assert!(
            osdk_core::trust::is_trusted(&temporary.path().join("config"), &config_path, None,)
                .unwrap()
        );

        let lock: toml::Value = std::fs::read_to_string(project.join("osdk.lock"))
            .unwrap()
            .parse()
            .unwrap();
        let tools = &lock["platforms"][platform_key()]["tools"];
        assert_eq!(tools["node"]["version"].as_str(), Some("20.0.0"));
        let npm = &tools["npm:fixture-cli"]["npm"];
        assert_eq!(npm["installer"].as_str(), Some(manager));
        assert_eq!(npm["scope"].as_str(), Some("project"));
        assert_eq!(npm["node_version"].as_str(), Some("20.0.0"));
        assert_eq!(npm["native_lock"]["kind"].as_str(), Some(manager));
        assert_eq!(npm["native_lock"]["sha256"].as_str().unwrap().len(), 64);
        let hook = run_isolated_in(temporary.path(), &nested, &["hook-env", "--shell", "bash"]);
        assert!(
            hook.status.success(),
            "{}",
            String::from_utf8_lossy(&hook.stderr)
        );
        let hook = String::from_utf8(hook.stdout).unwrap();
        assert!(hook.contains("/.osdk/npm-bin/generations/"), "{hook}");
        assert!(!hook.contains("/node_modules/.bin"), "{hook}");
        assert!(!temporary.path().join("installs/npm/fixture-cli").exists());
    }
}

#[cfg(unix)]
#[test]
fn project_npm_use_preserves_indirect_alias_key_while_curated_metadata_stays_canonical() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let nested = project.join("src");
    let project_bin = project.join("node_modules/.bin");
    std::fs::create_dir_all(&project_bin).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"npm@10.0.0","dependencies":{"fixture-cli":"^1"}}"#,
    )
    .unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\n\"tool.fixture\" = { version = \"npm:fixture-cli@1.0.0\", installer = \"npm\" }\n\"tool.fixture.same\" = \"npm:fixture-cli@1.2.3\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[sources]\nselection = \"ordered\"\n[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();

    let marker = temporary.path().join("npm.calls");
    let native_lock = project.join("package-lock.json");
    let installed_package = project.join("node_modules/fixture-cli");
    std::fs::create_dir_all(&installed_package).unwrap();
    std::fs::write(
        installed_package.join("package.json"),
        r#"{"name":"fixture-cli","version":"1.2.3","bin":{"fixture-cli":"cli.js"}}"#,
    )
    .unwrap();
    std::fs::write(installed_package.join("cli.js"), "fixture\n").unwrap();
    std::os::unix::fs::symlink(
        installed_package.join("cli.js"),
        project_bin.join("fixture-cli"),
    )
    .unwrap();
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        r#"#!/bin/sh
printf 'call\n' >> "$OSDK_TEST_MARKER"
printf 'args=%s\n' "$*" >> "$OSDK_TEST_MARKER"
printf '%s' "$OSDK_TEST_LOCK_CONTENTS" > "$OSDK_TEST_LOCK"
"#,
    );
    let marker_value = marker.display().to_string();
    let lock_value = native_lock.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        &nested,
        &["use", "tool.fixture@1.2.3"],
        &[
            ("OSDK_TEST_MARKER", marker_value.as_str()),
            ("OSDK_TEST_LOCK", lock_value.as_str()),
            ("OSDK_TEST_LOCK_CONTENTS", r#"{"lockfileVersion":3}"#),
            ("npm_config_registry", "https://registry.example.test/"),
            ("OSDK_SOURCE_MODE", "env"),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let config = std::fs::read_to_string(project.join("osdk.toml")).unwrap();
    assert!(config.contains("\"tool.fixture\" = {"), "{config}");
    assert!(
        config.contains("version = \"npm:fixture-cli@1.2.3\""),
        "{config}"
    );
    assert!(
        config.contains("\"tool.fixture.same\" = \"npm:fixture-cli@1.2.3\""),
        "{config}"
    );
    assert!(!config.contains("\"npm:fixture-cli\" = {"), "{config}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("pinned tool.fixture@1.2.3"), "{stdout}");

    let hook = run_isolated_in(temporary.path(), &nested, &["hook-env", "--shell", "bash"]);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let hook = String::from_utf8(hook.stdout).unwrap();
    assert!(hook.contains("/.osdk/npm-bin/generations/"), "{hook}");

    let calls = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(
        calls.lines().filter(|line| *line == "call").count(),
        1,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn project_npm_use_rejects_conflicting_aliases_before_installer_mutation() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let nested = project.join("src");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"packageManager":"npm@10.0.0"}"#,
    )
    .unwrap();
    let config_path = project.join("osdk.toml");
    let original_config = "[tools]\n\"tool.alpha\" = { version = \"npm:fixture-cli@1.0.0\", installer = \"npm\" }\n\"tool.beta\" = \"npm:fixture-cli@2.0.0\"\n";
    std::fs::write(&config_path, original_config).unwrap();
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[sources]\nselection = \"ordered\"\n[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();

    let marker = temporary.path().join("npm.calls");
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        "#!/bin/sh\nprintf 'called\n' >> \"$OSDK_TEST_MARKER\"\n",
    );
    let marker_value = marker.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        &nested,
        &["use", "tool.alpha@3.0.0"],
        &[
            ("OSDK_TEST_MARKER", marker_value.as_str()),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
        ],
    );

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("npm:fixture-cli"), "{stderr}");
    assert!(stderr.contains("tool.alpha"), "{stderr}");
    assert!(stderr.contains("3.0.0"), "{stderr}");
    assert!(stderr.contains("tool.beta"), "{stderr}");
    assert!(stderr.contains("2.0.0"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        original_config
    );
    assert!(!marker.exists());
    assert!(!project.join("osdk.lock").exists());
    assert!(!project.join(".osdk/npm-bin/current.json").exists());
}

#[cfg(unix)]
#[test]
fn project_npm_use_restores_manifest_and_lock_after_bin_validation_failure() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let nested = project.join("src");
    let project_bin = project.join("node_modules/.bin");
    let installed_package = project.join("node_modules/fixture-cli");
    std::fs::create_dir_all(&project_bin).unwrap();
    std::fs::create_dir_all(&installed_package).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    let old_manifest = br#"{"packageManager":"npm@10.0.0","devDependencies":{"kept":"1"}}"#;
    let old_lock = br#"{"lockfileVersion":3,"old":true}"#;
    std::fs::write(project.join("package.json"), old_manifest).unwrap();
    std::fs::write(project.join("package-lock.json"), old_lock).unwrap();
    std::fs::write(
        installed_package.join("package.json"),
        r#"{"name":"fixture-cli","version":"1.2.3","bin":{"fixture-cli":"cli.js"}}"#,
    )
    .unwrap();
    std::fs::write(installed_package.join("cli.js"), "fixture\n").unwrap();
    // A same-name opaque launcher is the post-install validation failure.
    std::fs::write(
        project_bin.join("fixture-cli"),
        "#!/bin/sh\necho hijacked\n",
    )
    .unwrap();
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        r#"#!/bin/sh
printf '%s' '{"packageManager":"npm@10.0.0","devDependencies":{"fixture-cli":"1.2.3"}}' > "$OSDK_TEST_MANIFEST"
printf '%s' '{"lockfileVersion":3,"new":true}' > "$OSDK_TEST_LOCK"
"#,
    );
    let manifest_path = project.join("package.json").display().to_string();
    let lock_path = project.join("package-lock.json").display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        &nested,
        &["use", "npm:fixture-cli@1.2.3", "-o", "installer=npm"],
        &[
            ("OSDK_TEST_MANIFEST", manifest_path.as_str()),
            ("OSDK_TEST_LOCK", lock_path.as_str()),
            ("npm_config_registry", "https://registry.example.test/"),
        ],
    );

    assert!(!output.status.success());
    assert_eq!(
        std::fs::read(project.join("package.json")).unwrap(),
        old_manifest
    );
    assert_eq!(
        std::fs::read(project.join("package-lock.json")).unwrap(),
        old_lock
    );
    assert!(!project.join("osdk.lock").exists());
    assert!(!project.join("osdk.toml").exists());
    assert!(!osdk_core::backend::npm_package::project_bin_current_path(&project).exists());
}

#[cfg(unix)]
#[test]
fn project_npm_use_rejects_and_rolls_back_native_lock_owner_switch() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let installed_package = project.join("node_modules/fixture-cli");
    let project_bin = project.join("node_modules/.bin");
    std::fs::create_dir_all(&installed_package).unwrap();
    std::fs::create_dir_all(&project_bin).unwrap();
    let manifest = br#"{"packageManager":"npm@10.0.0","devDependencies":{"fixture-cli":"1.2.3"}}"#;
    let package_lock = br#"{"lockfileVersion":3,"old":true}"#;
    std::fs::write(project.join("package.json"), manifest).unwrap();
    std::fs::write(project.join("package-lock.json"), package_lock).unwrap();
    std::fs::write(
        installed_package.join("package.json"),
        r#"{"name":"fixture-cli","version":"1.2.3","bin":{"fixture-cli":"cli.js"}}"#,
    )
    .unwrap();
    std::fs::write(installed_package.join("cli.js"), "fixture\n").unwrap();
    std::os::unix::fs::symlink(
        installed_package.join("cli.js"),
        project_bin.join("fixture-cli"),
    )
    .unwrap();
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        r#"#!/bin/sh
rm -f "$OSDK_TEST_OLD_LOCK"
printf 'lockfileVersion: 9.0\n' > "$OSDK_TEST_NEW_LOCK"
"#,
    );
    let old_lock = project.join("package-lock.json").display().to_string();
    let new_lock = project.join("pnpm-lock.yaml").display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["use", "npm:fixture-cli@1.2.3", "-o", "installer=npm"],
        &[
            ("OSDK_TEST_OLD_LOCK", old_lock.as_str()),
            ("OSDK_TEST_NEW_LOCK", new_lock.as_str()),
            ("npm_config_registry", "https://registry.example.test/"),
        ],
    );

    assert!(!output.status.success());
    assert_eq!(
        std::fs::read(project.join("package.json")).unwrap(),
        manifest
    );
    assert_eq!(
        std::fs::read(project.join("package-lock.json")).unwrap(),
        package_lock
    );
    assert!(!project.join("pnpm-lock.yaml").exists());
    assert!(!project.join("osdk.lock").exists());
    assert!(!project.join("osdk.toml").exists());
}

#[cfg(unix)]
#[test]
fn exec_registry_fallback_injects_only_the_manager_variable_and_runs_once() {
    let cases = [
        ("npm", "10.0.0", "npm", "install", 0usize),
        ("pnpm", "10.0.0", "pnpm", "add", 1usize),
        ("yarn", "1.22.22", "yarn", "install", 2usize),
        ("yarn", "4.10.3", "yarnpkg", "up", 3usize),
        ("bun", "1.2.3", "bun", "install", 4usize),
        ("deno", "2.4.0", "deno", "add", 5usize),
    ];
    let script = r#"#!/bin/sh
printf 'call\n' >> "$OSDK_TEST_MARKER"
printf '%s|%s|%s|%s|%s|%s\n' "${npm_config_registry-unset}" "${pnpm_config_registry-unset}" "${YARN_REGISTRY-unset}" "${YARN_NPM_REGISTRY_SERVER-unset}" "${BUN_CONFIG_REGISTRY-unset}" "${NPM_CONFIG_REGISTRY-unset}"
"#;

    for (manager, version, alias, subcommand, selected_index) in cases {
        // Each scenario owns its probes; slow earlier scenarios must not exhaust
        // a later scenario's server idle deadline under parallel CI load.
        let temporary = tempfile::tempdir().unwrap();
        let (unavailable, failing_server) = registry_fixture(1, false);
        let (healthy, healthy_server) = registry_fixture(1, true);
        write_registry_config(temporary.path(), &[&unavailable, &healthy]);
        write_fake_registry_manager(temporary.path(), manager, version, alias, script);
        let marker = temporary.path().join(format!("{manager}-{version}.calls"));
        let marker_value = marker.display().to_string();
        let request = format!("{manager}@{version}");
        let mut arguments = vec!["exec", "--tool", request.as_str()];
        if matches!(manager, "npm" | "pnpm" | "yarn") {
            arguments.extend(["--tool", "node@20.0.0"]);
        }
        arguments.extend(["--", alias, subcommand]);
        if manager == "deno" {
            arguments.push("npm:fixture");
        }
        let output = run_isolated_in_with_env(
            temporary.path(),
            temporary.path(),
            &arguments,
            &[("OSDK_TEST_MARKER", &marker_value)],
        );
        assert!(
            output.status.success(),
            "{manager}@{version}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "call\n");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let registry_line = stdout
            .lines()
            .find(|line| line.matches('|').count() == 5)
            .unwrap_or_else(|| panic!("missing registry environment line: {stdout}"));
        let values = registry_line
            .split('|')
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert_eq!(values.len(), 6);
        for (index, value) in values.iter().enumerate() {
            if index == selected_index || (manager == "pnpm" && index == 0) {
                assert_eq!(value, &healthy, "{manager}@{version}");
            } else {
                assert_eq!(value, "unset", "{manager}@{version}");
            }
        }
        failing_server.join().unwrap();
        healthy_server.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn exec_launcher_aliases_use_managed_canonical_binaries_once() {
    use std::os::unix::fs::PermissionsExt;

    for (manager, version, alias, canonical, subcommand, registry_index) in [
        ("pnpm", "10.0.0", "pnpx", "pnpm", "dlx", 1usize),
        ("bun", "1.2.3", "bunx", "bun", "x", 4usize),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let (healthy, server) = registry_fixture(1, true);
        write_registry_config(temporary.path(), &[&healthy]);

        let managed_log = temporary.path().join("managed.calls");
        let managed_log_value = managed_log.display().to_string();
        write_fake_registry_manager(
            temporary.path(),
            manager,
            version,
            canonical,
            r#"#!/bin/sh
printf '%s|%s|%s|%s|%s|%s|%s\n' "${npm_config_registry-unset}" "${pnpm_config_registry-unset}" "${YARN_REGISTRY-unset}" "${YARN_NPM_REGISTRY_SERVER-unset}" "${BUN_CONFIG_REGISTRY-unset}" "${NPM_CONFIG_REGISTRY-unset}" "$*" >> "$OSDK_TEST_MARKER"
"#,
        );

        let global_log = temporary.path().join("global.calls");
        let global_bin = temporary.path().join("global-bin");
        std::fs::create_dir_all(&global_bin).unwrap();
        let global_alias = global_bin.join(alias);
        std::fs::write(
            &global_alias,
            format!(
                "#!/bin/sh\nprintf 'global\n' >> {}\nexit 88\n",
                global_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&global_alias, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = global_bin.display().to_string();
        let request = format!("{manager}@{version}");
        let mut arguments = vec!["exec", "--tool", request.as_str()];
        if manager == "pnpm" {
            arguments.extend(["--tool", "node@20.0.0"]);
        }
        arguments.extend(["--", alias, "fixture-package", "--registry", "child-value"]);

        let output = run_isolated_in_with_env(
            temporary.path(),
            temporary.path(),
            &arguments,
            &[("PATH", &path), ("OSDK_TEST_MARKER", &managed_log_value)],
        );

        assert!(
            output.status.success(),
            "{alias}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = std::fs::read_to_string(&managed_log).unwrap();
        let fields = line.trim_end().split('|').collect::<Vec<_>>();
        assert_eq!(fields.len(), 7, "{alias}: {line}");
        for (index, value) in fields[..6].iter().enumerate() {
            if index == registry_index || (manager == "pnpm" && index == 0) {
                assert_eq!(*value, healthy, "{alias}");
            } else {
                assert_eq!(*value, "unset", "{alias}");
            }
        }
        assert_eq!(
            fields[6],
            format!("{subcommand} fixture-package --registry child-value"),
            "{alias}"
        );
        assert!(!global_log.exists(), "{alias} escaped to the user PATH");
        server.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn exec_registry_never_retries_a_failed_manager_command() {
    let temporary = tempfile::tempdir().unwrap();
    let (healthy, server) = registry_fixture(1, true);
    write_registry_config(temporary.path(), &[&healthy]);
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        "#!/bin/sh\nprintf 'call\n' >> \"$OSDK_TEST_MARKER\"\nexit 42\n",
    );
    let marker = temporary.path().join("calls");
    let marker_value = marker.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "exec",
            "--tool",
            "npm@10.0.0",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
            "install",
        ],
        &[("OSDK_TEST_MARKER", &marker_value)],
    );
    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "call\n");
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn exec_registry_all_unavailable_starts_no_manager_process() {
    let temporary = tempfile::tempdir().unwrap();
    let (unavailable, server) = registry_fixture(1, false);
    write_registry_config(temporary.path(), &[&unavailable]);
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        "#!/bin/sh\nprintf 'call\n' >> \"$OSDK_TEST_MARKER\"\n",
    );
    let marker = temporary.path().join("calls");
    let marker_value = marker.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "exec",
            "--tool",
            "npm@10.0.0",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
            "install",
        ],
        &[("OSDK_TEST_MARKER", &marker_value)],
    );
    assert!(!output.status.success());
    assert!(!marker.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("command was not started"));
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn exec_registry_respects_explicit_env_and_cli_registry_without_probing() {
    let temporary = tempfile::tempdir().unwrap();
    let dead = unused_loopback_registry();
    // `mode = "env"` is what now means "obey the explicit registry and do not
    // probe". A bare environment variable no longer ends planning: it became one
    // more candidate to rank, so that an unreachable mirror in the environment
    // loses to a working one instead of winning by default. Without this the
    // dead candidate below is probed, every probe fails, and the command is
    // refused -- which is correct behaviour, just not what this test is about.
    write_registry_config_with_sources(temporary.path(), &[&dead], Some("env"));
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        r#"#!/bin/sh
printf 'call\n' >> "$OSDK_TEST_MARKER"
printf '%s\n' "${npm_config_registry-unset}"
"#,
    );

    let env_marker = temporary.path().join("env.calls");
    let env_marker_value = env_marker.display().to_string();
    let explicit = "https://private.example.test/";
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "exec",
            "--tool",
            "npm@10.0.0",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
            "install",
        ],
        &[
            ("OSDK_TEST_MARKER", &env_marker_value),
            ("npm_config_registry", explicit),
        ],
    );
    assert!(output.status.success());
    assert_eq!(std::fs::read_to_string(env_marker).unwrap(), "call\n");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == explicit),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    let cli_marker = temporary.path().join("cli.calls");
    let cli_marker_value = cli_marker.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "exec",
            "--tool",
            "npm@10.0.0",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
            "install",
            "--registry",
            explicit,
        ],
        &[("OSDK_TEST_MARKER", &cli_marker_value)],
    );
    assert!(output.status.success());
    assert_eq!(std::fs::read_to_string(cli_marker).unwrap(), "call\n");
}

#[cfg(unix)]
#[test]
fn exec_registry_passes_through_non_fetch_commands_without_probing() {
    let temporary = tempfile::tempdir().unwrap();
    // Explicit npm execution must not validate an unrelated Yarn declaration.
    std::fs::write(
        temporary.path().join("package.json"),
        r#"{"packageManager":"yarn@https://unrelated.invalid/archive"}"#,
    )
    .unwrap();
    let dead = unused_loopback_registry();
    write_registry_config(temporary.path(), &[&dead]);
    write_fake_registry_manager(
        temporary.path(),
        "npm",
        "10.0.0",
        "npm",
        r#"#!/bin/sh
printf 'call\n' >> "$OSDK_TEST_MARKER"
printf '%s\n' "${npm_config_registry-unset}"
"#,
    );
    let marker = temporary.path().join("calls");
    let marker_value = marker.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "exec",
            "--tool",
            "npm@10.0.0",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
            "--version",
        ],
        &[("OSDK_TEST_MARKER", &marker_value)],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "call\n");
    assert!(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == "unset"));
}

#[cfg(unix)]
#[test]
fn exec_registry_passes_through_when_yarn_major_is_unknown() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let dead = unused_loopback_registry();
    write_registry_config(temporary.path(), &[&dead]);
    let node_install = temporary.path().join("installs/node/20.0.0");
    let yarn = node_install.join("bin/yarn");
    std::fs::create_dir_all(yarn.parent().unwrap()).unwrap();
    std::fs::write(
        &yarn,
        r#"#!/bin/sh
printf 'call\n' >> "$OSDK_TEST_MARKER"
printf '%s|%s\n' "${YARN_REGISTRY-unset}" "${YARN_NPM_REGISTRY_SERVER-unset}"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&yarn, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(node_install.join(".osdk-complete"), b"").unwrap();
    let marker = temporary.path().join("calls");
    let marker_value = marker.display().to_string();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "--verbose",
            "exec",
            "--tool",
            "node@20.0.0",
            "--",
            "yarn",
            "install",
        ],
        &[("OSDK_TEST_MARKER", &marker_value)],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "call\n");
    assert!(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == "unset|unset"));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Yarn major is unknown"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn registry_test_reports_candidate_health_and_selection() {
    let temporary = tempfile::tempdir().unwrap();
    let (unavailable, failing_server) = registry_fixture(1, false);
    let (healthy, healthy_server) = registry_fixture(1, true);
    write_registry_config(temporary.path(), &[&unavailable, &healthy]);
    let output = run_isolated(temporary.path(), &["registry", "test", "npm"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    failing_server.join().unwrap();
    healthy_server.join().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("npm:"), "{stdout}");
    assert!(stdout.contains("unavailable"), "{stdout}");
    assert!(stdout.contains("healthy"), "{stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line.contains("selected") && line.contains(&healthy)),
        "{stdout}"
    );
    assert!(stdout.contains("npm_config_registry"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn registry_test_without_manager_checks_every_supported_mode() {
    let temporary = tempfile::tempdir().unwrap();
    let (healthy, server) = registry_fixture(6, true);
    write_registry_config(temporary.path(), &[&healthy]);
    // A synthetic credential makes Python explicitly pass through without
    // accessing a real index. Node modes still exercise all six local probes.
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["registry", "test"],
        &[("UV_INDEX_FIXTURE_USERNAME", "fixture-user")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    for manager in [
        "npm:",
        "pnpm:",
        "yarn-classic:",
        "yarn-berry:",
        "bun:",
        "deno:",
        "python:",
    ] {
        assert!(stdout.contains(manager), "missing {manager} in {stdout}");
    }
}

#[test]
fn registry_help_is_localized() {
    let temporary = tempfile::tempdir().unwrap();
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["registry", "test", "--help"],
        &[("OSDK_LANG", "zh")],
    );
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("探测项目依赖 Registry"), "{stdout}");
    assert!(stdout.contains("要测试的包管理器"), "{stdout}");
    assert!(!stdout.contains("help.registry"), "{stdout}");
}

#[test]
fn native_container_help_is_localized() {
    let temporary = tempfile::tempdir().unwrap();
    let pull = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["container", "pull", "--help"],
        &[("OSDK_LANG", "zh")],
    );
    assert!(pull.status.success());
    let pull = String::from_utf8(pull.stdout).unwrap();
    for expected in [
        "原生运行时拉取一次镜像",
        "containerd 守护进程地址",
        "namespace",
    ] {
        assert!(pull.contains(expected), "{pull}");
    }

    let prune = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["container", "prune", "--help"],
        &[("OSDK_LANG", "zh")],
    );
    assert!(prune.status.success());
    let prune = String::from_utf8(prune.stdout).unwrap();
    for expected in ["窄范围原生清理", "精确 sha256 预览 ID", "Docker context"] {
        assert!(prune.contains(expected), "{prune}");
    }
    assert!(prune.contains("带 schema 版本的 JSON"), "{prune}");

    for arguments in [
        vec!["container", "doctor", "--help"],
        vec!["container", "cache", "status", "--help"],
        vec!["container", "registry", "test", "--help"],
    ] {
        let output = run_isolated_in_with_env(
            temporary.path(),
            temporary.path(),
            &arguments,
            &[("OSDK_LANG", "zh")],
        );
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(output.contains("结果不健康时再以非零状态退出"), "{output}");
    }

    let apply = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &["container", "mirrors", "apply", "--help"],
        &[("OSDK_LANG", "zh")],
    );
    assert!(apply.status.success());
    let apply = String::from_utf8(apply.stdout).unwrap();
    for expected in ["测速、确认并原子应用", "精确原生配置文件", "本次计划 ID"]
    {
        assert!(apply.contains(expected), "{apply}");
    }
}

/// A complete isolated install of @antfu/ni on node 1.0.0, as npm leaves it.
#[cfg(unix)]
fn write_isolated_ni(root: &Path, version: &str, installer: Option<&str>) -> PathBuf {
    let mut options = std::collections::BTreeMap::from([
        ("__osdk_node_version".into(), "1.0.0".into()),
        ("__osdk_npm_scope".into(), "project".into()),
    ]);
    if let Some(installer) = installer {
        options.insert("installer".into(), installer.into());
    }
    let identity = osdk_core::tool::InstallIdentity::new(
        "npm:@antfu/ni",
        version,
        osdk_core::platform::Platform::current().to_string(),
        osdk_core::tool::InstallScope::Isolated,
        &options,
        vec![osdk_core::tool::InstallDependency {
            kind: osdk_core::tool::InstallDependencyKind::Runtime,
            id: "node".into(),
            version: "1.0.0".into(),
            identity: None,
        }],
        std::collections::BTreeMap::new(),
    )
    .unwrap();
    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(root.join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    let install_root = osdk_core::dirs::InstallLocator::new(&dirs, identity.clone())
        .unwrap()
        .install_root()
        .to_path_buf();
    let project_root = install_root.join("project");
    let package_root = project_root.join("node_modules/@antfu/ni");
    let target = package_root.join("bin/ni.js");
    write_executable(&target, "#!/bin/sh\nexit 0\n");
    std::fs::write(
        package_root.join("package.json"),
        format!(r#"{{"name":"@antfu/ni","version":"{version}","bin":{{"ni":"bin/ni.js"}}}}"#),
    )
    .unwrap();
    std::fs::write(
        project_root.join("package.json"),
        format!(
            r#"{{"name":"osdk-dynamic-npm-tool","private":true,"dependencies":{{"@antfu/ni":"{version}"}}}}"#
        ),
    )
    .unwrap();
    // A real npm lockfile: JSON, `lockfileVersion` 2 or 3, with the tool
    // keyed by its install path. Feeding pnpm's YAML to a file named
    // package-lock.json makes the graph unparseable, and the install is then
    // dropped for "invalid provider evidence" without anything saying so.
    let lockfile = serde_json::to_string_pretty(&serde_json::json!({
        "name": "osdk-dynamic-npm-tool",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "osdk-dynamic-npm-tool",
                "dependencies": { "@antfu/ni": version },
            },
            "node_modules/@antfu/ni": {
                "version": version,
                "resolved": format!(
                    "https://registry.example.test/@antfu/ni/-/ni-{version}.tgz"
                ),
                "integrity": "sha512-fixture-integrity",
            },
        },
    }))
    .unwrap();
    std::fs::write(project_root.join("package-lock.json"), &lockfile).unwrap();
    let launcher = project_root.join("node_modules/.bin/ni");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &launcher).unwrap();
    let mut manifest = osdk_core::inventory::DynamicToolManifest::from_identity(identity).unwrap();
    manifest.bins = vec![osdk_core::inventory::DynamicToolBin {
        name: "ni".into(),
        path: "project/node_modules/.bin/ni".into(),
        ..Default::default()
    }];
    manifest.write_atomic(&install_root).unwrap();
    std::fs::write(
        osdk_core::backend::npm_package::npm_receipt_path(&install_root),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "provider": "npm-package",
            "package": "@antfu/ni",
            "installer": "npm",
            "node_version": "1.0.0",
            "build_policy": "deny",
            "graph_sha256": osdk_core::pipeline::verify::hash_bytes(
                lockfile.as_bytes(),
                osdk_core::pipeline::HashAlgo::Sha256,
            ),
            "root_integrity": "sha512-fixture-integrity",
            // The graph's root_source is the lockfile's `resolved` URL, not
            // the request string -- it must match what npm_graph_identity
            // reads back out of the lockfile written above.
            "root_source": format!(
                "https://registry.example.test/@antfu/ni/-/ni-{version}.tgz"
            )
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();
    install_root
}

#[cfg(unix)]
fn write_fixture_node(root: &Path) {
    let node_install = root.join("installs/node/1.0.0/bin/node");
    write_executable(&node_install, "#!/bin/sh\nexit 0\n");
    std::fs::write(root.join("installs/node/1.0.0/.osdk-complete"), b"").unwrap();
}

#[cfg(unix)]
#[test]
fn reshim_keeps_same_dynamic_backend_across_multiple_installed_versions() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\n\"tool.ni\" = \"npm:@antfu/ni@1.1.0\"\nnode = \"1.0.0\"\n",
    )
    .unwrap();

    let shim_bin_dir = temporary.path().join("bin");
    write_executable(
        &shim_bin_dir.join("osdk-shim"),
        "#!/bin/sh\nprintf 'shim placeholder\\n'\n",
    );
    let data_bin = temporary.path().join("data/bin");
    std::fs::create_dir_all(&data_bin).unwrap();
    std::os::unix::fs::symlink(shim_bin_dir.join("osdk-shim"), data_bin.join("osdk-shim")).unwrap();

    for version in ["1.0.0", "1.1.0"] {
        write_isolated_ni(temporary.path(), version, None);
    }
    write_fixture_node(temporary.path());

    let output = run_isolated_in_with_env(
        temporary.path(),
        &project,
        &["reshim"],
        &[
            ("PATH", shim_bin_dir.to_str().unwrap()),
            ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shim_path = temporary.path().join("data/shims/ni");
    assert!(
        shim_path.exists(),
        "{}\nshims: {:?}\nstdout:\n{}\nstderr:\n{}",
        shim_path.display(),
        std::fs::read_dir(temporary.path().join("data/shims")).map(|entries| entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>()),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A complete global install of @antfu/ni on node 1.0.0, as npm leaves it.
#[cfg(unix)]
fn write_global_ni(root: &Path, version: &str) -> PathBuf {
    let identity = osdk_core::tool::InstallIdentity::new(
        "npm:@antfu/ni",
        version,
        osdk_core::platform::Platform::current().to_string(),
        osdk_core::tool::InstallScope::Global,
        &std::collections::BTreeMap::from([("installer".into(), "npm".into())]),
        vec![osdk_core::tool::InstallDependency {
            kind: osdk_core::tool::InstallDependencyKind::Runtime,
            id: "node".into(),
            version: "1.0.0".into(),
            identity: None,
        }],
        std::collections::BTreeMap::new(),
    )
    .unwrap();
    let installs = root.join("installs").display().to_string();
    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(installs.clone()),
        _ => None,
    })
    .unwrap();
    let install_root = osdk_core::dirs::InstallLocator::new(&dirs, identity.clone())
        .unwrap()
        .install_root()
        .to_path_buf();
    write_executable(
        &install_root.join("bin/ni"),
        &format!("#!/bin/sh\necho global {version}\n"),
    );
    let mut manifest = osdk_core::inventory::DynamicToolManifest::from_identity(identity).unwrap();
    manifest.bins = vec![osdk_core::inventory::DynamicToolBin {
        name: "ni".into(),
        path: "bin/ni".into(),
        ..Default::default()
    }];
    manifest.write_atomic(&install_root).unwrap();
    // Global installs live in the prefix's own node_modules and record no lock.
    let package = install_root.join("lib/node_modules/@antfu/ni");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        format!(r#"{{"name":"@antfu/ni","version":"{version}"}}"#),
    )
    .unwrap();
    std::fs::write(
        install_root.join(".osdk-npm-receipt.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "provider": "npm-package",
            "package": "@antfu/ni",
            "installer": "npm",
            "node_version": "1.0.0",
            "build_policy": "deny",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();
    install_root
}

/// A plain npm uninstall removes the isolated install and nothing of the
/// user-level one: not its selection, its files, or its command.
#[cfg(unix)]
#[test]
fn plain_npm_uninstall_leaves_the_global_install_alone() {
    const PIN: &str = "[tools]\nnode = \"1.0.0\"\n\"npm:@antfu/ni\" = { version = \"=1.0.0\", installer = \"npm\" }\n";
    for (isolated, declared, installer, selector) in [
        // A global pin written later must not hide an older default install.
        ("1.1.0", false, None, "npm:@antfu/ni@1.1.0"),
        ("1.0.0", false, None, "npm:@antfu/ni@=1.0.0"),
        ("1.1.0", false, Some("npm"), "npm:@antfu/ni@1.1.0"),
        ("1.0.0", true, None, "npm:@antfu/ni@1.0.0"),
        ("1.1.0", true, None, "npm:@antfu/ni@1.1.0"),
        ("1.1.0", true, None, "npm:@antfu/ni@=1.1.0"),
    ] {
        let case = format!("{selector}, declared: {declared}");
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/config.toml"), PIN).unwrap();
        let platform =
            osdk_core::version::lock_pin::platform_key(osdk_core::platform::Platform::current());
        let lock = format!(
            r#"schema = 4
[platforms.{platform}.tools."npm:@antfu/ni"]
request = "1.0.0"
version = "1.0.0"
[platforms.{platform}.tools."npm:@antfu/ni".options]
installer = "npm"
[platforms.{platform}.tools."npm:@antfu/ni".npm]
package = "@antfu/ni"
scope = "global"
installer = "npm"
node_version = "1.0.0"
"#
        );
        std::fs::write(root.join("config/osdk.lock"), &lock).unwrap();
        let tools = if declared {
            format!("[tools]\nnode = \"1.0.0\"\n\"npm:@antfu/ni\" = \"{isolated}\"\n")
        } else {
            String::new()
        };
        std::fs::write(project.join("osdk.toml"), tools).unwrap();
        let shim = root.join("bin/osdk-shim");
        write_executable(&shim, "#!/bin/sh\nprintf 'shim placeholder\\n'\n");
        std::fs::create_dir_all(root.join("data/bin")).unwrap();
        std::os::unix::fs::symlink(&shim, root.join("data/bin/osdk-shim")).unwrap();
        write_fixture_node(root);
        let global = write_global_ni(root, "1.0.0");
        let local = write_isolated_ni(root, isolated, installer);
        let run = |directory: &Path, arguments: &[&str]| {
            run_isolated_in_with_env(
                root,
                directory,
                arguments,
                &[
                    ("PATH", root.join("bin").to_str().unwrap()),
                    ("OSDK_TRUSTED_CONFIG_PATHS", project.to_str().unwrap()),
                ],
            )
        };
        let reshim = run(root, &["reshim"]);
        let command = root.join("data/shims/ni");
        assert!(
            command.exists(),
            "{case}: {}",
            String::from_utf8_lossy(&reshim.stderr)
        );

        let output = run(&project, &["--offline", "--yes", "uninstall", selector]);
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!local.exists(), "{case}");
        assert!(global.join("bin/ni").is_file(), "{case}");
        assert_eq!(
            std::fs::read_to_string(root.join("config/config.toml")).unwrap(),
            PIN,
            "{case}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("config/osdk.lock")).unwrap(),
            lock
        );
        assert!(command.exists(), "{case}: the global command is gone");

        // Only the global install remains. A repeated request leaves it intact.
        let again = run(&project, &["--offline", "--yes", "uninstall", selector]);
        assert!(!again.status.success(), "{case}");
        let reason = String::from_utf8_lossy(&again.stderr).into_owned();
        assert!(
            reason.contains("The global installation is unchanged."),
            "{case}: {reason}"
        );
        assert!(reason.contains("--global"), "{case}: {reason}");
        assert!(global.join("bin/ni").is_file(), "{case}");
    }
}

#[cfg(unix)]
#[test]
fn plain_npm_uninstall_reports_an_unverified_copy_without_suggesting_global_removal() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    write_fixture_node(root);
    let isolated = write_isolated_ni(root, "1.0.0", None);
    let lock = isolated.join("project/package-lock.json");
    std::fs::write(&lock, "{}").unwrap();
    let reason = |lang| {
        let out = run_isolated(
            root,
            &[
                "--lang",
                lang,
                "--offline",
                "--yes",
                "uninstall",
                "npm:@antfu/ni@1.0.0",
            ],
        );
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    assert!(!reason("en").contains("--global"));
    let global = write_global_ni(root, "1.0.0");
    let en = reason("en");
    assert!(
        en.contains(
            "No verified isolated installation of npm:@antfu/ni matches this request. \
             The global installation is unchanged. --global targets the global installation."
        ),
        "{en}"
    );
    let zh = reason("zh");
    assert!(
        zh.contains(
            "未找到符合本次请求且通过校验的 npm:@antfu/ni 隔离安装。\
             全局安装未改动。--global 用于卸载全局安装。"
        ),
        "{zh}"
    );
    assert_eq!(std::fs::read_to_string(lock).unwrap(), "{}");
    assert!(global.join("bin/ni").is_file());
}

#[cfg(unix)]
#[test]
fn plain_npm_uninstall_requires_an_unambiguous_isolated_identity() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    write_fixture_node(root);
    let default = write_isolated_ni(root, "1.0.0", None);
    let npm = write_isolated_ni(root, "1.0.0", Some("npm"));
    let global = write_global_ni(root, "1.0.0");
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[tools]\nnode='1.0.0'\n'npm:@antfu/ni'={version='1.0.0', installer='npm'}\n",
    )
    .unwrap();
    let uninstall = |selector| run_isolated(root, &["--offline", "--yes", "uninstall", selector]);
    let ambiguous = uninstall("npm:@antfu/ni@1.0.0");
    assert!(!ambiguous.status.success(), "{ambiguous:?}");
    assert!(
        String::from_utf8_lossy(&ambiguous.stderr).contains("multiple installed identities"),
        "{ambiguous:?}"
    );
    assert!(default.is_dir() && npm.is_dir());

    let other = uninstall("npm:@antfu/ni[installer=pnpm]@1.0.0");
    assert!(!other.status.success(), "{other:?}");
    assert!(
        !String::from_utf8_lossy(&other.stderr).contains("--global"),
        "{other:?}"
    );
    assert!(default.is_dir() && npm.is_dir());

    let selected = uninstall("npm:@antfu/ni[installer=npm]@=1.0.0");
    assert!(selected.status.success(), "{selected:?}");
    assert!(default.is_dir() && !npm.exists());
    assert!(global.is_dir());
    let selected = uninstall("npm:@antfu/ni[installer=auto]@1.0.0");
    assert!(selected.status.success(), "{selected:?}");
    assert!(!default.exists() && global.is_dir());
}

#[cfg(unix)]
#[test]
fn plain_npm_uninstall_keeps_project_and_alias_option_precedence() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    write_fixture_node(root);
    let default = write_isolated_ni(root, "1.0.0", None);
    let npm = write_isolated_ni(root, "1.0.0", Some("npm"));
    let project = "[tools]\n'npm:@antfu/ni'='1.0.0'\nchosen={version='npm:@antfu/ni@1.0.0', installer='npm'}\n";
    std::fs::write(root.join("osdk.toml"), project).unwrap();
    let uninstall = |selector| run_isolated(root, &["--offline", "--yes", "uninstall", selector]);
    let chosen = uninstall("chosen@=1.0.0");
    assert!(chosen.status.success(), "{chosen:?}");
    assert!(default.is_dir() && !npm.exists());
    let direct = uninstall("npm:@antfu/ni@1");
    assert!(direct.status.success(), "{direct:?}");
    assert!(!default.exists());
    assert_eq!(
        std::fs::read_to_string(root.join("osdk.toml")).unwrap(),
        project
    );
}

#[cfg(unix)]
#[test]
fn plain_npm_uninstall_resolves_project_options_before_global_keys() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    write_fixture_node(root);
    let default = write_isolated_ni(root, "1.0.0", None);
    let other = write_isolated_ni(root, "1.1.0", None);
    let global = write_global_ni(root, "1.0.0");
    std::fs::create_dir_all(root.join("config")).unwrap();
    let config = root.join("config/config.toml");
    let project = root.join("osdk.toml");
    let uninstall = |selector| run_isolated(root, &["--offline", "--yes", "uninstall", selector]);
    let user = "[tools]\nnode='1.0.0'\n'npm:@antfu/ni'={version='1.0.0', installer='npm'}\n";
    let alias = "[tools]\nchosen={version='npm:@antfu/ni@1.0.0', installer='pnpm'}\n";
    std::fs::write(&config, user).unwrap();
    for declaration in [
        alias,
        "[tools]\nchosen='npm:@antfu/ni[installer=pnpm]@1.0.0'\n",
    ] {
        std::fs::write(&project, declaration).unwrap();
        for selector in ["npm:@antfu/ni@1.0.0", "chosen@=1.0.0"] {
            let out = uninstall(selector);
            assert!(!out.status.success(), "{out:?}");
            assert!(default.is_dir() && other.is_dir() && global.is_dir());
        }
    }
    for options in [
        "[installer=private-marker]",
        "[installer=pnpm",
        "[installer=npm,installer=pnpm]",
    ] {
        std::fs::write(
            &project,
            format!("[tools]\nchosen='npm:@antfu/ni{options}@1.0.0'\n"),
        )
        .unwrap();
        let invalid = uninstall("npm:@antfu/ni@1.0.0");
        assert!(!invalid.status.success(), "{invalid:?}");
        assert!(
            !String::from_utf8_lossy(&invalid.stderr).contains("private-marker"),
            "{invalid:?}"
        );
        assert!(default.is_dir() && other.is_dir() && global.is_dir());
    }
    let mixed = "[tools]\n'npm:@antfu/NI'={version='1.0.0', installer='pnpm'}\n";
    std::fs::write(&project, mixed).unwrap();
    for selector in ["npm:@antfu/NI@1.0.0", "npm:@antfu/ni@1.0.0"] {
        let out = uninstall(selector);
        assert!(!out.status.success(), "{out:?}");
        assert!(default.is_dir() && other.is_dir() && global.is_dir());
    }
    std::fs::write(&project, format!("{mixed}'npm:@antfu/ni'='1.0.0'\n")).unwrap();
    let conflict = uninstall("npm:@antfu/ni@1.0.0");
    assert!(!conflict.status.success(), "{conflict:?}");
    assert!(default.is_dir() && other.is_dir() && global.is_dir());
    let global_alias =
        "[tools]\nnode='1.0.0'\nfromuser={version='npm:@antfu/ni@1.0.0', installer='npm'}\n";
    std::fs::write(&config, global_alias).unwrap();
    for declaration in [
        alias,
        "[tools]\n'npm:@antfu/ni'={version='1.0.0', installer='pnpm'}\n",
    ] {
        std::fs::write(&project, declaration).unwrap();
        for selector in ["fromuser@1", "fromuser@=1.1.0", "npm:@antfu/ni@1.0.0"] {
            let out = uninstall(selector);
            assert!(!out.status.success(), "{out:?}");
            assert!(default.is_dir() && other.is_dir() && global.is_dir());
        }
    }

    // Neither the global key nor alphabetical alias order can break a tie.
    std::fs::write(
        &project,
        format!("{alias}another='npm:@antfu/ni@1.0.0'\nunrelated='npm:other[installer=bad'\n"),
    )
    .unwrap();
    let conflict = uninstall("npm:@antfu/ni@1.0.0");
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("conflicting project npm aliases"),
        "{conflict:?}"
    );
    assert!(default.is_dir() && other.is_dir() && global.is_dir());
    let chosen = uninstall("npm:@antfu/ni[installer=auto]@1.0.0");
    assert!(chosen.status.success(), "{chosen:?}");
    assert!(!default.exists() && other.is_dir() && global.is_dir());
    assert_eq!(std::fs::read_to_string(config).unwrap(), global_alias);
}

#[cfg(unix)]
#[test]
fn native_container_pull_preserves_foreground_output_and_exit_code() {
    let temporary = tempfile::tempdir().unwrap();
    let bin = temporary.path().join("native-bin");
    let calls = temporary.path().join("pull.calls");
    write_executable(
        &bin.join("docker"),
        "#!/bin/sh\nprintf '%s\n' \"$@\" > \"$OSDK_NATIVE_CALLS\"\nprintf 'native pull stdout\n'\nprintf 'native pull stderr\n' >&2\nexit 23\n",
    );

    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "container",
            "pull",
            "ubuntu:24.04",
            "--runtime",
            "docker",
            "--platform",
            "Linux/X64",
        ],
        &[
            ("PATH", bin.to_str().unwrap()),
            ("OSDK_NATIVE_CALLS", calls.to_str().unwrap()),
        ],
    );

    assert_eq!(output.status.code(), Some(23));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "native pull stdout\n"
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "native pull stderr\n"
    );
    assert_eq!(
        std::fs::read_to_string(calls).unwrap(),
        "image\npull\n--platform\nlinux/amd64\ndocker.io/library/ubuntu:24.04\n"
    );
}

#[cfg(unix)]
#[test]
fn explicit_containerd_pull_requires_and_forwards_target_selectors() {
    let temporary = tempfile::tempdir().unwrap();
    let missing = run_isolated(
        temporary.path(),
        &["container", "pull", "alpine:3", "--runtime", "containerd"],
    );
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--address"));

    let bin = temporary.path().join("native-bin");
    let calls = temporary.path().join("ctr.calls");
    write_executable(
        &bin.join("ctr"),
        "#!/bin/sh\nprintf '%s\n' \"$@\" > \"$OSDK_NATIVE_CALLS\"\nexit 0\n",
    );
    let output = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "container",
            "pull",
            "alpine:3",
            "--runtime",
            "containerd",
            "--address",
            "unix:///run/private/containerd.sock",
            "--namespace",
            "k8s.io",
        ],
        &[
            ("PATH", bin.to_str().unwrap()),
            ("OSDK_NATIVE_CALLS", calls.to_str().unwrap()),
        ],
    );
    assert!(output.status.success());
    assert_eq!(
        std::fs::read_to_string(calls).unwrap(),
        "--address\n/run/private/containerd.sock\n--namespace\nk8s.io\nimages\npull\ndocker.io/library/alpine:3\n"
    );
}

#[cfg(unix)]
#[test]
fn native_container_prune_previews_then_requires_exact_id_and_preserves_exit_code() {
    let temporary = tempfile::tempdir().unwrap();
    // This tests preview identity and exit propagation, not probe latency.
    // Parallel integration processes can exhaust the default 1.5-second budget.
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[container]\nprobe_timeout_ms = 10000\n",
    )
    .unwrap();
    let bin = temporary.path().join("native-bin");
    let calls = temporary.path().join("prune.calls");
    write_executable(
        &bin.join("docker"),
        "#!/bin/sh\nif [ \"$1\" = context ] && [ \"$2\" = inspect ]; then\n  printf '[{\"Name\":\"team-context\",\"Endpoints\":{\"docker\":{\"Host\":\"unix:///var/run/docker.sock\"}}}]\n'\n  exit 0\nfi\nprintf '%s\n' \"$@\" > \"$OSDK_NATIVE_CALLS\"\nprintf 'native prune stdout\n'\nprintf 'native prune stderr\n' >&2\nexit 37\n",
    );
    let common_env = [
        ("PATH", bin.to_str().unwrap()),
        ("OSDK_NATIVE_CALLS", calls.to_str().unwrap()),
    ];
    let preview = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "container",
            "prune",
            "--runtime",
            "docker",
            "--scope",
            "images",
            "--context",
            "team-context",
        ],
        &common_env,
    );
    assert!(
        preview.status.success(),
        "preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(!calls.exists());
    let preview_stdout = String::from_utf8(preview.stdout).unwrap();
    let preview_id = preview_stdout
        .split_whitespace()
        .find(|value| value.starts_with("sha256:"))
        .expect("preview id");

    let mismatch = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "--yes",
            "container",
            "prune",
            "--runtime",
            "docker",
            "--scope",
            "images",
            "--context",
            "team-context",
            "--execute",
            "--accept-preview",
            "sha256:wrong",
        ],
        &common_env,
    );
    assert!(!mismatch.status.success());
    assert!(!calls.exists());

    let executed = run_isolated_in_with_env(
        temporary.path(),
        temporary.path(),
        &[
            "--yes",
            "container",
            "prune",
            "--runtime",
            "docker",
            "--scope",
            "images",
            "--context",
            "team-context",
            "--execute",
            "--accept-preview",
            preview_id,
        ],
        &common_env,
    );
    assert_eq!(executed.status.code(), Some(37));
    let stdout = String::from_utf8(executed.stdout).unwrap();
    assert!(stdout.contains(preview_id), "{stdout}");
    assert!(stdout.contains("native prune stdout"), "{stdout}");
    assert_eq!(
        String::from_utf8(executed.stderr).unwrap(),
        "native prune stderr\n"
    );
    assert_eq!(
        std::fs::read_to_string(calls).unwrap(),
        "--host\nunix:///var/run/docker.sock\nimage\nprune\n--force\n"
    );
}

fn parsed_json(output: std::process::Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not one JSON document: {error}; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn write_minimal_model_snapshot(root: &Path) {
    let snapshot = root.join("data/models/fixture/snapshots/snapshot-one");
    std::fs::create_dir_all(&snapshot).unwrap();
    let file = snapshot.join("loras/fixture.safetensors");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"fixture model bytes").unwrap();
    let cas_hash = osdk_core::store::hash_file(&file).unwrap();
    let sha256 =
        osdk_core::pipeline::verify::hash_file(&file, osdk_core::pipeline::HashAlgo::Sha256)
            .unwrap();
    let manifest = serde_json::json!({
        "schema": 1,
        "name": "fixture",
        "provider": "civitai",
        "repository": "456",
        "requested_revision": "123",
        "revision": "123",
        "endpoint": "https://civitai.com",
        "variant": "safetensors",
        "kind": "lora",
        "family": "sdxl",
        "derived_from": "hf:stabilityai/stable-diffusion-xl-base-1.0@main",
        "files": [{
            "path": "loras/fixture.safetensors",
            "size": 19,
            "cas_hash": cas_hash,
            "sha256": sha256
        }],
        "created_at": 1
    });
    std::fs::write(
        snapshot.join(".osdk-model.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(snapshot.join(".osdk-complete"), b"").unwrap();
    std::fs::write(
        root.join("data/models/fixture/current.json"),
        br#"{"snapshot":"snapshot-one"}"#,
    )
    .unwrap();
}

#[test]
fn model_machine_json_documents_are_parseable_and_versioned() {
    let temporary = tempfile::tempdir().unwrap();
    write_minimal_model_snapshot(temporary.path());
    let stable_link = temporary.path().join("data/models/fixture/current");
    assert!(!osdk_core::store::dirlink::exists(&stable_link));

    let list = parsed_json(run_isolated(temporary.path(), &["model", "list", "--json"]));
    assert_eq!(list["schema_version"], 1);
    assert_eq!(list["models"].as_array().unwrap().len(), 1);
    assert_eq!(list["models"][0]["name"], "fixture");
    assert_eq!(list["models"][0]["provider"], "civitai");
    assert_eq!(list["models"][0]["stable_path_available"], false);
    assert_eq!(
        list["models"][0]["files"][0]["path"],
        "loras/fixture.safetensors"
    );

    let show = parsed_json(run_isolated(
        temporary.path(),
        &["model", "show", "fixture", "--json"],
    ));
    assert_eq!(show["schema_version"], 1);
    assert_eq!(show["model"]["revision"], "123");
    assert_eq!(show["model"]["variant"], "safetensors");
    assert_eq!(show["model"]["kind"], "lora");
    assert_eq!(show["model"]["family"], "sdxl");
    assert_eq!(
        show["model"]["derived_from"],
        "hf:stabilityai/stable-diffusion-xl-base-1.0@main"
    );
    assert_eq!(show["model"]["stable_path_available"], false);

    let verify = parsed_json(run_isolated(
        temporary.path(),
        &["model", "verify", "fixture", "--json"],
    ));
    assert_eq!(verify["schema_version"], 1);
    assert_eq!(verify["status"], "verified");
    assert_eq!(verify["model"]["files"].as_array().unwrap().len(), 1);
    assert_eq!(verify["model"]["stable_path_available"], false);
    assert!(
        !osdk_core::store::dirlink::exists(&stable_link),
        "read-only JSON commands must not create the stable link"
    );

    let path = parsed_json(run_isolated(
        temporary.path(),
        &["model", "path", "fixture", "--stable", "--json"],
    ));
    assert_eq!(path["schema_version"], 1);
    assert_eq!(path["name"], "fixture");
    assert_eq!(path["stable"], true);
    assert!(path["path"]
        .as_str()
        .unwrap()
        .replace('\\', "/")
        .ends_with("data/models/fixture/current"));
    assert!(osdk_core::store::dirlink::exists(&stable_link));
}
#[test]
fn model_view_machine_json_covers_empty_state_without_human_text() {
    let temporary = tempfile::tempdir().unwrap();

    let list = parsed_json(run_isolated(
        temporary.path(),
        &["model", "view", "list", "--json"],
    ));
    assert_eq!(list["schema_version"], 1);
    assert_eq!(list["views"], serde_json::json!([]));

    let path = parsed_json(run_isolated(
        temporary.path(),
        &["model", "view", "path", "comfyui", "--json"],
    ));
    assert_eq!(path["schema_version"], 1);
    assert_eq!(path["consumer"], "comfyui");
    assert!(path["path"]
        .as_str()
        .unwrap()
        .replace('\\', "/")
        .ends_with("data/views/comfyui/default"));

    let doctor = parsed_json(run_isolated(
        temporary.path(),
        &["model", "view", "doctor", "comfyui", "--json"],
    ));
    assert_eq!(doctor["schema_version"], 1);
    assert_eq!(doctor["status"], "healthy");
    assert_eq!(doctor["models"], serde_json::json!([]));
}

#[test]
fn model_sync_jsonl_is_one_versioned_event_per_line() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::write(
        temporary.path().join("osdk.toml"),
        "[models.first]\nsource = \"hf:owner/first@main\"\n\n[models.second]\nsource = \"ms:owner/second@master\"\n",
    )
    .unwrap();

    let output = run_isolated(temporary.path(), &["model", "sync", "--dry-run", "--jsonl"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "machine diagnostics: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("bad JSONL line `{line}`: {error}"))
        })
        .collect();
    assert_eq!(events.len(), 3, "{stdout}");
    assert!(events.iter().all(|event| event["schema_version"] == 1));
    assert_eq!(events[0]["event"], "model");
    assert_eq!(events[0]["status"], "planned");
    assert_eq!(events[0]["dry_run"], true);
    assert_eq!(events[2]["event"], "summary");
    assert_eq!(events[2]["changed"], 2);
}

#[test]
fn model_machine_failure_keeps_stdout_empty_and_exits_nonzero() {
    let temporary = tempfile::tempdir().unwrap();
    let output = run_isolated(temporary.path(), &["model", "show", "missing", "--json"]);
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!output.stderr.is_empty());
}
fn view_list_empty(output: &std::process::Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no model views configured"),
        "empty list output: {stdout}"
    );
}

#[test]
fn model_view_offline_contract() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| run_isolated(temp.path(), args);

    // 1. List with nothing configured.
    view_list_empty(&run(&["model", "view", "list"]));

    // 2. add refuses an unpulled model with an actionable message (not a raw
    //    io error).
    let output = run(&["model", "view", "add", "comfyui", "ghost"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not materialized") && stderr.contains("osdk model sync ghost"),
        "expected actionable unmaterialized error, got: {stderr}"
    );
    // Nothing was persisted after the failed add.
    view_list_empty(&run(&["model", "view", "list"]));

    // 3. path prints the stable, profile-scoped view root.
    let output = run(&["model", "view", "path", "comfyui"]);
    assert!(output.status.success());
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(
        path.replace('\\', "/").ends_with("views/comfyui/default"),
        "unexpected stable view path: {path}"
    );

    // 4. remove of a nonexistent view is a benign "nothing to remove".
    let output = run(&["model", "view", "remove", "comfyui"]);
    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("nothing to remove"),
        "got: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    // 5. export prints a fragment with a unique key and, critically, no
    //    is_default (research 搂5.11: that flag silently reorders name
    //    collisions against the user's own roots).
    let output = run(&["model", "view", "export", "comfyui"]);
    assert!(output.status.success());
    let fragment = String::from_utf8_lossy(&output.stdout);
    assert!(fragment.contains("osdk-comfyui-default:"), "{fragment}");
    assert!(fragment.contains("base_path:"), "{fragment}");
    assert!(
        !fragment.to_ascii_lowercase().contains("is_default"),
        "export must never emit is_default: {fragment}"
    );
}

#[test]
fn model_view_export_to_merge_is_idempotent_and_preserves_user_yaml() {
    let temp = tempfile::tempdir().unwrap();
    let yaml = temp.path().join("extra_model_paths.yaml");
    // Pre-existing user content that must survive repeated osdk merges.
    std::fs::write(
        &yaml,
        "# my user header\nmy_own:\n  base_path: /elsewhere\n  checkpoints: ckpt\n",
    )
    .unwrap();
    let run = |args: &[&str]| run_isolated(temp.path(), args);
    let y = yaml.to_str().unwrap();

    run(&["model", "view", "export", "comfyui", "--to", y]);
    run(&["model", "view", "export", "comfyui", "--to", y]);

    let body = std::fs::read_to_string(&yaml).unwrap();
    // User block untouched and still present once.
    assert!(body.contains("my_own:"));
    assert_eq!(body.matches("my_own:").count(), 1);
    // Managed block present exactly once despite two exports.
    assert_eq!(body.matches("osdk-comfyui-default:").count(), 1);
    assert!(!body.to_ascii_lowercase().contains("is_default"));

    let _ = Path::new("");
}

/// `osdk deps` with no `[deps]` section reports what it found and stops.
///
/// Running `npm ci` because a package.json exists would be precisely the kind of
/// implicit large side effect osdk avoids: a bare `install` does not fetch models
/// either. The grouping matters too -- four Node providers read the same
/// `package.json`, so one line per provider would claim four findings where there
/// is one project.
#[test]
fn deps_without_a_declaration_reports_candidates_without_installing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\n").unwrap();

    let output = run_isolated_in(root, &project, &["deps"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("no `[deps]` section"), "{stdout}");
    assert!(stdout.contains("package.json"), "{stdout}");
    // Assert the *shape*, not just that the words appear: one manifest line, and
    // each provider named once. A per-provider loop would print the manifest four
    // times and still contain the right words somewhere.
    let manifest_lines = stdout
        .lines()
        .filter(|line| line.trim_end().ends_with("package.json"))
        .count();
    assert_eq!(
        manifest_lines, 1,
        "the one manifest must be listed once, not once per provider: {stdout}"
    );
    let candidate_lines: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("candidates:"))
        .collect();
    assert_eq!(candidate_lines.len(), 1, "{stdout}");
    assert!(!stdout.contains("[deps."), "{stdout}");
    assert!(
        candidate_lines[0]
            .trim()
            .ends_with("candidates: bun, npm, pnpm, yarn"),
        "each provider exactly once, in a stable order: {stdout}"
    );
    // Nothing was installed: the read-only report must not have created a
    // dependency directory. Checking the filesystem rather than the exit code is
    // the point -- a successful exit says nothing about side effects.
    assert!(
        !project.join("node_modules").exists(),
        "reporting must not install"
    );
}

#[test]
fn deps_compares_same_root_manifests_before_suggesting_a_provider() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join("pyproject.toml"), "[project]\nname='demo'\n").unwrap();
    std::fs::write(root.join("requirements.txt"), "").unwrap();
    for locked in [false, true] {
        if locked {
            std::fs::write(root.join("uv.lock"), "").unwrap();
        }
        let out = run_isolated(root, &["deps", "--list"]);
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("candidates: pip-requirements"), "{text}");
        assert!(text.contains("candidates: uv"), "{text}");
        assert!(!text.contains("[deps.pip-requirements]"), "{text}");
        assert_eq!(
            text.matches("[deps.uv]").count(),
            usize::from(locked),
            "{text}"
        );
    }
}

#[test]
fn deps_lists_disabled_candidates_without_recommending_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join("osdk.toml"), "[deps]\ndisable=['pnpm']\n").unwrap();
    std::fs::write(root.join("package.json"), "{}").unwrap();
    std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
    std::fs::write(root.join("go.mod"), "module example.test/demo\n").unwrap();
    for lang in ["en", "zh"] {
        let out = run_isolated(root, &["--lang", lang, "deps", "--list", "--explain"]);
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("bun, npm, pnpm, yarn"), "{text}");
        assert!(text.contains("deps.disable"), "{text}");
        assert!(!text.contains("no `[deps]` section"), "{text}");
        assert!(!text.contains("[deps.pnpm]"), "{text}");
        assert!(text.contains("[deps.go]"), "{text}");
    }
}

#[test]
fn deps_suggests_only_an_unambiguous_provider_without_a_declaration() {
    for (manifest, locks, expected) in [
        (r#"{"packageManager":"pnpm@10.1.2"}"#, &[][..], Some("pnpm")),
        ("{}", &["package-lock.json"], Some("npm")),
        (
            r#"{"packageManager":"yarn@4.1.0"}"#,
            &["yarn.lock"],
            Some("yarn"),
        ),
        (r#"{"packageManager":"pnpm@10.1.2"}"#, &["yarn.lock"], None),
        ("{}", &["pnpm-lock.yaml", "yarn.lock"], None),
        (r#"{"packageManager":"pnpm"}"#, &[], None),
        (r#"{"packageManager":"pnpm@latest"}"#, &[], None),
        (
            r#"{"packageManager":"https://private-marker@example.test"}"#,
            &[],
            None,
        ),
        (
            r#"{"packageManager":"pnpm@10.1.2+private-marker"}"#,
            &[],
            None,
        ),
        (r#"{"packageManager":"cargo@1.2.3"}"#, &[], None),
        (r#"{"packageManager":false}"#, &["pnpm-lock.yaml"], None),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("package.json"), manifest).unwrap();
        for lock in locks {
            std::fs::write(root.join(lock), "").unwrap();
        }
        for args in [
            &["deps", "--list", "--explain"][..],
            &["--lang", "zh", "deps", "--dry-run"],
            &["deps", "--no-install-tools"],
        ] {
            let out = run_isolated(root, args);
            assert!(out.status.success(), "{out:?}");
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(text.contains("bun, npm, pnpm, yarn"), "{text}");
            assert!(!text.contains("private-marker"));
            assert!(!String::from_utf8_lossy(&out.stderr).contains("private-marker"));
            assert_eq!(
                text.matches("[deps.").count(),
                usize::from(expected.is_some()),
                "{text}"
            );
            if let Some(owner) = expected {
                assert!(text.contains(&format!("[deps.{owner}]")), "{text}");
            } else if args.contains(&"zh") {
                assert!(text.contains("核对清单"), "{text}");
            } else {
                assert!(text.contains("Check the manifest"), "{text}");
            }
        }
        assert!(!root.join("node_modules").exists());
        assert!(!root.join("osdk.toml").exists());
        assert!(!root.join("osdk.lock").exists());
    }
}

/// The frozen/non-frozen decision is osdk's, made by looking for the native
/// lockfile itself rather than by passing a flag and hoping.
///
/// This exists because two of the four Node installers do not fail without a
/// lockfile: `yarn@1` and `bun` accept a freeze-ish invocation and install
/// anyway. Delegating the check would therefore be silently wrong on half the
/// matrix, so osdk checks, and says so when it has to fall back.
/// A declared provider is automatic without saying so, and `auto = false` opts out.
///
/// Goes through the real binary because the default is a user-visible promise: a
/// unit test on the struct would pass even if the CLI never consulted the field.
/// `--dry-run` is what makes the observation safe -- no package manager is
/// required, yet the decision to act is still printed.
#[test]
fn a_declared_provider_is_automatic_unless_it_opts_out() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();

    // Default: the provider is listed, so an automatic run would cover it.
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(
        listed.contains("pnpm"),
        "a declared provider must be visible to deps: {listed}"
    );

    // `auto = false` must not remove it from an explicit run: naming the command
    // is its own opt-in, and a flag that silently disabled `osdk deps` itself
    // would be the worse failure.
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\nauto = false\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(
        listed.contains("pnpm"),
        "`auto = false` must not hide the provider from an explicit run: {listed}"
    );
}

/// `--no-deps` is accepted on every entry point that materializes dependencies.
///
/// Exists because the three flags are declared separately, so one can be dropped
/// while the other two keep the feature looking intact. A missing flag is a clap
/// parse error (exit 2), which this distinguishes from a command that ran.
#[test]
fn no_deps_is_accepted_by_install_run_and_exec() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n").unwrap();

    for args in [
        vec!["install", "--no-deps", "--help"],
        vec!["run", "--no-deps", "--help"],
        vec!["exec", "--no-deps", "--help"],
    ] {
        let output = run_isolated_in(root, &project, &args);
        // `--help` succeeds; an unknown argument would have failed first, so
        // success here is specifically evidence that the flag exists.
        assert!(
            output.status.success(),
            "`{}` must accept --no-deps: {output:?}",
            args.join(" ")
        );
    }
}

#[test]
fn deps_downgrades_from_frozen_only_when_it_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n").unwrap();

    // No lockfile: non-frozen, and the downgrade is reported rather than silent.
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("warning:"), "{stdout}");
    assert!(stdout.contains("no pnpm-lock.yaml"), "{stdout}");
    assert!(
        !stdout.contains("--frozen-lockfile"),
        "must not claim to freeze without a lockfile: {stdout}"
    );
    assert!(stdout.contains("--ignore-scripts"), "{stdout}");

    // `--frozen` turns that fallback into an error instead of a warning.
    let output = run_isolated_in(root, &project, &["deps", "--frozen", "--dry-run"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("requires a native lockfile"), "{stderr}");

    // With a lockfile present, the frozen flag appears and the warning goes.
    std::fs::write(project.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--frozen-lockfile"), "{stdout}");
    assert!(
        !stdout.contains("warning:"),
        "nothing was downgraded: {stdout}"
    );
}

/// yarn is dispatched on its major version, because classic and berry disagree
/// on both flags that matter.
///
/// Berry 4.6.0 rejects `--ignore-scripts` outright (`Unknown Syntax Error`), so
/// it has to be `YARN_ENABLE_SCRIPTS=false`; classic accepts berry's
/// `--immutable` and then neither freezes nor blocks scripts, which is the worst
/// of the two failure modes because it looks like it worked.
#[test]
fn deps_dispatches_yarn_on_its_major_version() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.yarn]\n").unwrap();
    std::fs::write(project.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();

    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","packageManager":"yarn@4.6.0"}"#,
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("YARN_ENABLE_SCRIPTS=false"), "{stdout}");
    assert!(stdout.contains("--immutable"), "{stdout}");
    assert!(
        !stdout.contains("--ignore-scripts"),
        "berry rejects that flag: {stdout}"
    );

    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","packageManager":"yarn@1.22.19"}"#,
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--frozen-lockfile"), "{stdout}");
    assert!(stdout.contains("--ignore-scripts"), "{stdout}");
    assert!(
        !stdout.contains("--immutable"),
        "classic accepts it and ignores it, which is worse than refusing: {stdout}"
    );
    assert!(!stdout.contains("YARN_ENABLE_SCRIPTS"), "{stdout}");
}

#[test]
fn deps_never_echoes_an_unknown_manager_in_ownership_errors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join("osdk.toml"), "[deps.pnpm]\n").unwrap();
    for (name, lang, message) in [
        (
            "https://user:private-marker@example.test",
            "en",
            "unsupported",
        ),
        ("private-marker\\n[deps.npm]@1.0.0", "zh", "不支持"),
        ("cargo@1.0.0", "en", "unsupported"),
    ] {
        std::fs::write(
            root.join("package.json"),
            format!(r#"{{"packageManager":"{name}"}}"#),
        )
        .unwrap();
        for flags in [
            &["--list", "--explain"][..],
            &["--dry-run"],
            &["--no-install-tools"],
        ] {
            let out = run_isolated(root, &[&["--lang", lang, "deps"][..], flags].concat());
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!stderr.contains("private-marker"));
            assert!(!String::from_utf8_lossy(&out.stdout).contains("private-marker"));
            assert!(!stderr.contains("[deps."));
            assert!(
                stderr.contains("package.json") && stderr.contains("packageManager"),
                "{stderr}"
            );
            assert!(stderr.contains(message), "{stderr}");
        }
        // The next iteration also exercises the lock conflict branch.
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
    }
    assert!(!root.join("node_modules").exists());
}

/// Discovery is fail-closed in both directions it can go wrong.
///
/// A manifest that will not parse is an error, not a skip: silently walking past
/// it would install the wrong project's dependencies (or none) and report
/// success. And a declared package manager that disagrees with the lockfile on
/// disk is refused rather than guessed, the same judgement `npm_tools` already
/// makes.
#[test]
fn deps_discovery_is_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n").unwrap();

    std::fs::write(project.join("package.json"), "{ this is not json").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("package.json"), "{stderr}");

    // A declaration that contradicts the enabled provider: refused, because
    // running pnpm over a project whose manifest says yarn would produce a
    // second lockfile and a working tree nobody declared.
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","packageManager":"yarn@4.6.0"}"#,
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("declares package manager `yarn`"),
        "{stderr}"
    );
    assert!(stderr.contains("provider `pnpm`"), "{stderr}");

    // A declaration that contradicts the lockfile on disk: also refused, and
    // this is the case that needs both providers enabled to be visible at all.
    // osdk only looks for the lockfiles of providers the project turned on, so
    // the check is reported against the provider that owns the file.
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n\n[deps.yarn]\n").unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","packageManager":"pnpm@12.5.1"}"#,
    )
    .unwrap();
    std::fs::write(project.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("declares `pnpm`"), "{stderr}");
    assert!(stderr.contains("owned by `yarn`"), "{stderr}");
}

/// Both directions of the trust boundary, in one test so neither can drift.
///
/// Declaring a provider must be free: gating it would mean re-approving a config
/// for every ordinary line, which teaches nothing and trains the user to click
/// through the prompts that do matter. Redirecting the registry must not be free.
/// And neither may block tool dispatch -- the `[sys.pkg]` accident was exactly a
/// trust requirement leaking into `cargo --version`.
#[test]
fn deps_trust_gates_the_registry_but_not_the_declaration() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();

    std::fs::write(
        project.join("osdk.toml"),
        "[deps.pnpm]\nauto = true\nsources = [\"package.json\"]\n",
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(
        output.status.success(),
        "an ordinary declaration must not need approval: {output:?}"
    );

    std::fs::write(
        project.join("osdk.toml"),
        "[deps.pnpm.registries.npm]\ndefault = \"https://registry.example.com/\"\n",
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("deps.pnpm.registries"), "{stderr}");

    // Same untrusted config: dispatching a tool must still work.
    let output = run_isolated_in(root, &project, &["current"]);
    assert!(
        output.status.success(),
        "a deps trust requirement must not reach tool dispatch: {output:?}"
    );
}

/// `--no-install-tools` refuses rather than acquiring a package manager, and
/// refuses *without side effects*.
///
/// This is the CI switch: a run there should use the tools an explicit
/// `osdk install` put in place, so that it cannot quietly acquire a different
/// version than the one that was reviewed. The assertions therefore check the
/// filesystem, not just the exit code -- "it failed" and "it failed after
/// installing half of something" look identical from the status alone.
#[test]
fn deps_refuses_to_acquire_tools_when_told_not_to() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n").unwrap();

    let output = run_isolated_in(root, &project, &["deps", "--no-install-tools"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--no-install-tools"), "{stderr}");
    // The message has to name the command that would fix it; "not installed" on
    // its own leaves the user to guess the spec.
    assert!(stderr.contains("osdk install"), "{stderr}");

    assert!(
        !root.join("installs").join("node").exists(),
        "nothing may be acquired"
    );
    assert!(
        !project.join("node_modules").exists(),
        "nothing may be installed"
    );
    // A failed run must not record freshness: doing so would make the *next*
    // run report "up to date" for a tree that was never populated, turning one
    // visible failure into a silently broken working tree.
    assert!(
        !root.join("cache").join("deps").exists(),
        "a failed run must not record freshness"
    );
}

/// Freshness distinguishes its reasons, and each reason is reachable.
///
/// Asserted together because "stale" on its own is not evidence of anything --
/// a decision function that always returned `Stale` would satisfy any single
/// case. The three paths here fail for three different, named reasons, and the
/// no-recorded-run case is what a first run must hit.
#[test]
fn deps_freshness_reports_a_distinguishable_reason() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pnpm]\n").unwrap();

    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
    assert!(stdout.contains("no recorded successful run"), "{stdout}");

    // A provider whose declared sources match nothing must not be called fresh.
    // A predicate that matches no files is vacuously true, which would dress up
    // "nothing was checked" as "nothing changed".
    std::fs::write(
        project.join("osdk.toml"),
        "[deps.pnpm]\nsources = [\"does-not-exist.json\"]\n",
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
}

/// The Python providers plan the commands their measured behaviour requires.
///
/// Two of those requirements are counter-intuitive enough to be worth pinning
/// from the CLI, not just from unit tests:
///
/// * `uv sync --frozen` does **not** verify the lock is current -- measured, it
///   exits 0 and installs a stale set. `--locked` is the flag that checks. A test
///   asserting merely "a freeze flag is present" would accept the weaker command.
/// * source builds must be denied with `--no-build`, never with `UV_NO_BUILD`:
///   the variable is silently ignored by `uv pip install`, so a plan that relied
///   on it would look safe while building every sdist locally.
#[test]
fn python_deps_plan_locked_and_deny_source_builds() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"p\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.uv]\n").unwrap();

    // No lock: reported, and without a freeze flag it does not have the right to.
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("no uv.lock"), "{stdout}");
    // Assert flags against the command line itself. Reading them off the whole
    // output would let a word in a warning decide a claim about the command --
    // "no uv.lock in ..." and "--locked" are easy to confuse that way.
    let command = stdout
        .lines()
        .find(|line| line.contains("would run in"))
        .unwrap_or_else(|| panic!("no command line in output: {stdout}"));
    assert!(!command.contains("--locked"), "{command}");
    assert!(command.contains("--no-build"), "{command}");
    assert!(
        !stdout.contains("UV_NO_BUILD"),
        "the env var is ignored by `uv pip install`; a flag is required: {stdout}"
    );
    // The interpreter must come from osdk, never from uv reaching out.
    assert!(stdout.contains("UV_PYTHON_DOWNLOADS=never"), "{stdout}");

    // With a lock, `--locked` appears -- not just `--frozen`.
    std::fs::write(project.join("uv.lock"), "version = 1\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let command = stdout
        .lines()
        .find(|line| line.contains("would run in"))
        .unwrap_or_else(|| panic!("no command line in output: {stdout}"));
    assert!(
        command.contains("--locked"),
        "`--frozen` alone accepts a stale lock: {command}"
    );
    assert!(!stdout.contains("warning:"), "{stdout}");
}

/// A requirements file is an input to resolution, not an exact environment set.
///
/// Even `aiohttp==3.14.3` only pins a root package. `uv pip sync` installs that
/// one package and omits/removes multidict, yarl and the rest of its transitive
/// closure. The dry-run assertion is deliberately on the command line: it must
/// use resolver-backed `pip install -r`, must never use `pip sync`, and must not
/// claim the plan is frozen merely because root versions use `==`.
#[test]
fn pip_requirements_resolves_the_transitive_closure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pip-requirements]\n").unwrap();
    std::fs::write(project.join("requirements.txt"), "aiohttp==3.14.3\n").unwrap();

    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let command = stdout
        .lines()
        .find(|line| line.contains("would run in"))
        .unwrap_or_else(|| panic!("no command line in output: {stdout}"));
    assert!(
        command.contains("pip install --requirements requirements.txt"),
        "{command}"
    );
    assert!(
        !command.contains("pip sync"),
        "sync treats roots as the complete set and drops transitive deps: {command}"
    );
    assert!(
        stdout.contains("not a complete dependency lock"),
        "{stdout}"
    );

    let output = run_isolated_in(root, &project, &["deps", "--frozen", "--dry-run"]);
    assert!(
        !output.status.success(),
        "top-level == pins must not masquerade as a complete lock: {output:?}"
    );
}

/// The reference closure is visible, and when it cannot be followed the
/// provider is stale rather than hashing a partial set that could look fresh.
///
/// A requirements file can pull in another with `-r`/`-c`; uv reads it, so it
/// is an input. `--explain` must show the derived file, and a remote or
/// `${VAR}` reference (unreadable offline) must surface a stale reason instead
/// of being ignored.
#[test]
fn pip_requirements_explain_lists_tracked_inputs_and_incomplete_closure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(project.join("requirements")).unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.pip-requirements]\n").unwrap();
    std::fs::write(
        project.join("requirements.txt"),
        "-r requirements/base.txt\n",
    )
    .unwrap();
    std::fs::write(project.join("requirements/base.txt"), "aiohttp==3.14.3\n").unwrap();

    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let normalized_stdout = stdout.replace("\\\\", "/").replace('\\', "/");
    assert!(stdout.contains("tracked inputs:"), "{stdout}");
    assert!(
        normalized_stdout.contains("requirements/base.txt"),
        "{stdout}"
    );
    assert!(!stdout.contains("tracked inputs incomplete"), "{stdout}");

    // A `file:` URI names a local file through URL syntax that freshness does
    // not resolve. Joining it onto the project produced a `file:/...` path that
    // never existed, so the real contents stayed out of the fingerprint. Treat
    // it as an incomplete input instead: the decision is stale and the reason
    // is explained, so the installer runs rather than reporting fresh.
    let base = project.join("requirements/base.txt");
    let text = base.to_string_lossy().replace('\\', "/");
    let uri = if text.starts_with('/') {
        format!("file:{text}")
    } else {
        format!("file:///{text}")
    };
    std::fs::write(project.join("requirements.txt"), format!("-r {uri}\n")).unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
    assert!(stdout.contains("tracked inputs incomplete"), "{stdout}");
    assert!(stdout.contains("file: URI"), "{stdout}");

    std::fs::write(
        project.join("requirements.txt"),
        "-r https://example.invalid/req.txt\n",
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
    assert!(stdout.contains("tracked inputs incomplete"), "{stdout}");
    assert!(
        stdout.contains("requirements reference closure is incomplete"),
        "{stdout}"
    );

    std::fs::write(project.join("requirements.txt"), "-r -\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
    assert!(stdout.contains("tracked inputs incomplete"), "{stdout}");
    assert!(stdout.contains("standard input"), "{stdout}");
}

/// A custom command that invokes uv reads the same requirements closure as the
/// built-in Python provider. The adapter is selected from the executable, not
/// from the provider name, so `--explain` must expose nested inputs and refuse a
/// fresh decision when the closure cannot be followed.
#[test]
fn custom_uv_run_tracks_requirements_reference_closure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(project.join("requirements")).unwrap();
    let config = project.join("osdk.toml");
    std::fs::write(
        &config,
        "[deps.python-install]\nrun = [\"uv\", \"pip\", \"install\", \"-r\", \"requirements.txt\"]\nsources = [\"requirements.txt\"]\noutputs = []\n",
    )
    .unwrap();
    std::fs::write(
        project.join("requirements.txt"),
        "-r requirements/base.txt\n",
    )
    .unwrap();
    std::fs::write(project.join("requirements/base.txt"), "idna==3.10\n").unwrap();
    let trusted = config.display().to_string();

    let output = run_isolated_in_with_env(
        root,
        &project,
        &["deps", "--list", "--explain"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", trusted.as_str())],
    );
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let normalized_stdout = stdout.replace("\\\\", "/").replace('\\', "/");
    assert!(
        normalized_stdout.contains("requirements/base.txt"),
        "{stdout}"
    );
    assert!(!stdout.contains("tracked inputs incomplete"), "{stdout}");

    std::fs::write(
        project.join("requirements.txt"),
        "-c ${CONSTRAINTS_DIR}/constraints.txt\n",
    )
    .unwrap();
    let output = run_isolated_in_with_env(
        root,
        &project,
        &["deps", "--list", "--explain"],
        &[("OSDK_TRUSTED_CONFIG_PATHS", trusted.as_str())],
    );
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
    assert!(stdout.contains("tracked inputs incomplete"), "{stdout}");
}

/// The whole reason `--verify` exists: freshness reports fresh while the
/// environment is broken.
///
/// This is the control that decides whether the layer is real or decoration.
/// Nothing in `sources` changes here -- only the installed tree is tampered with
/// -- so the hash still matches and L0 is satisfied. If `--verify` also passed,
/// it would be checking nothing worth checking.
///
/// The tampering is done directly rather than through a package manager so the
/// test needs no network: the receipt format is what is under test, and it is the
/// same file npm would have written.
#[test]
fn verify_finds_tampering_that_freshness_cannot_see() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(project.join("package-lock.json"), "{}\n").unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.npm]\n").unwrap();

    // A receipt exactly as npm writes it, with the tree it describes.
    let nm = project.join("node_modules");
    std::fs::create_dir_all(nm.join("is-odd")).unwrap();
    std::fs::create_dir_all(nm.join("is-number")).unwrap();
    std::fs::write(
        nm.join(".package-lock.json"),
        r#"{"packages":{"":{},"node_modules/is-odd":{"version":"3.0.1"},"node_modules/is-number":{"version":"6.0.0"}}}"#,
    )
    .unwrap();
    std::fs::write(
        nm.join("is-odd/package.json"),
        r#"{"name":"is-odd","version":"3.0.1"}"#,
    )
    .unwrap();
    std::fs::write(
        nm.join("is-number/package.json"),
        r#"{"name":"is-number","version":"6.0.0"}"#,
    )
    .unwrap();

    // Clean: passes, and says how much it looked at. "0 problems" and "nothing
    // examined" must not read the same.
    let output = run_isolated_in(root, &project, &["deps", "--verify"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("2 entries verified"), "{stdout}");

    // Tamper with the installed tree only. Nothing in `sources` moves.
    std::fs::write(
        nm.join("is-odd/package.json"),
        r#"{"name":"is-odd","version":"9.9.9"}"#,
    )
    .unwrap();

    let output = run_isolated_in(root, &project, &["deps", "--verify"]);
    assert!(
        !output.status.success(),
        "a swapped version must fail verification: {output:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("is version 9.9.9 but was installed as 3.0.1"),
        "{stdout}"
    );

    // Deleting a package is caught too, and named.
    std::fs::remove_dir_all(nm.join("is-number")).unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--verify"]);
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("node_modules/is-number is missing"),
        "{stdout}"
    );
}

/// An environment with no receipt is not silently a pass.
///
/// `checked == 0` with an empty finding list would be a vacuous pass -- the shape
/// AGENTS.md warns about, where "nothing was checked" is dressed up as "nothing
/// is wrong". So the absence of a receipt is itself reported.
#[test]
fn verify_refuses_to_pass_an_environment_it_cannot_check() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(project.join("osdk.toml"), "[deps.npm]\n").unwrap();

    // No node_modules at all: unverifiable, and therefore not clean.
    let output = run_isolated_in(root, &project, &["deps", "--verify"]);
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no install receipt"),
        "an unverifiable environment must not read as verified: {stdout}"
    );

    // `--verify` must not install anything on its way to checking.
    assert!(
        !project.join("node_modules").exists(),
        "verification is a check, not a command that changes the environment"
    );
}

/// go, cargo and deno each plan their own real frozen mode, and go is never
/// allowed to swap its toolchain.
///
/// These three share a property Node does not: their fetch step does not execute
/// dependency code (measured -- `cargo fetch` leaves no `target/`, so `build.rs`
/// never ran), so there is no `--ignore-scripts` equivalent to pass. The test
/// asserts that too, because adding one "for symmetry" would either be rejected
/// by the tool or quietly do nothing.
///
/// `GOTOOLCHAIN=local` is the load-bearing line: the default `auto` was measured
/// to attempt `go: downloading go1.99.0` when `go.mod` asks for a newer Go, which
/// would run the fetch under a toolchain osdk neither chose nor verified.
#[test]
fn native_providers_plan_real_freezes_and_pin_the_toolchain() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();

    for (provider, manifest, manifest_body, lock, expected_freeze) in [
        ("go", "go.mod", "module p\n\ngo 1.21\n", "go.sum", None),
        (
            "cargo",
            "Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n",
            "Cargo.lock",
            Some("--locked"),
        ),
        ("deno", "deno.json", "{}\n", "deno.lock", Some("--frozen")),
    ] {
        let project = root.join(provider);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(manifest), manifest_body).unwrap();
        std::fs::write(project.join("osdk.toml"), format!("[deps.{provider}]\n")).unwrap();

        // No lock: the downgrade is reported, never silent.
        let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
        assert!(output.status.success(), "{provider}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("warning:"), "{provider}: {stdout}");
        let command = stdout
            .lines()
            .find(|line| line.contains("would run in"))
            .unwrap_or_else(|| panic!("{provider}: no command in {stdout}"));
        if let Some(flag) = expected_freeze {
            assert!(
                !command.contains(flag),
                "{provider} must not claim to freeze without a lock: {command}"
            );
        }
        // No flag borrowed from another ecosystem.
        for foreign in ["--ignore-scripts", "--no-build", "--frozen-lockfile"] {
            assert!(
                !command.contains(foreign),
                "{provider} got `{foreign}` from elsewhere: {command}"
            );
        }
        if provider == "go" {
            assert!(
                command.contains("GOTOOLCHAIN=local"),
                "the default `auto` downloads a toolchain osdk did not choose: {command}"
            );
        }

        // With a lock, the real freeze flag appears.
        std::fs::write(project.join(lock), "").unwrap();
        let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
        assert!(output.status.success(), "{provider}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let command = stdout
            .lines()
            .find(|line| line.contains("would run in"))
            .unwrap_or_else(|| panic!("{provider}: no command in {stdout}"));
        if let Some(flag) = expected_freeze {
            assert!(command.contains(flag), "{provider}: {command}");
        }
        assert!(
            !stdout.contains("warning:"),
            "{provider} had nothing to downgrade: {stdout}"
        );
        if provider == "go" {
            // Pinned regardless of the lock: the hazard is unrelated to it.
            assert!(command.contains("GOTOOLCHAIN=local"), "{command}");
        }
    }
}

/// Discovery stays fail-closed for the new ecosystems.
///
/// A manifest that cannot be parsed must be an error rather than a skip -- for the
/// same reason as everywhere else: walking silently past a broken `Cargo.toml`
/// would install the wrong project's dependencies, or none, and report success.
///
/// This replaced an earlier test asserting "a valid go.mod is not parsed as JSON",
/// which turned out to be unfalsifiable: `node::declared_manager` returns early
/// when the ecosystem is not Node, so a misrouted `go.mod` was harmless and the
/// assertion passed either way. It was a probe outside the mechanism it claimed to
/// cover. This one fails when validation is absent.
#[test]
fn native_manifests_are_validated_rather_than_skipped() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();

    // Cargo.toml is TOML and deno.json is JSON, so both can be checked.
    for (provider, manifest, broken) in [
        ("cargo", "Cargo.toml", "[package\nname = broken"),
        ("deno", "deno.json", "{not json"),
    ] {
        let project = root.join(provider);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(manifest), broken).unwrap();
        std::fs::write(project.join("osdk.toml"), format!("[deps.{provider}]\n")).unwrap();

        let output = run_isolated_in(root, &project, &["deps", "--list"]);
        assert!(
            !output.status.success(),
            "{provider}: a broken manifest must not be skipped: {output:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(manifest), "{provider}: {stderr}");
    }

    // And the valid versions are accepted, so the check above is discriminating
    // rather than "always fails".
    for (provider, manifest, valid) in [
        (
            "cargo",
            "Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n",
        ),
        ("deno", "deno.json", "{}\n"),
        ("go", "go.mod", "module p\n\ngo 1.21\n"),
    ] {
        let project = root.join(format!("{provider}-ok"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(manifest), valid).unwrap();
        std::fs::write(project.join("osdk.toml"), format!("[deps.{provider}]\n")).unwrap();

        let output = run_isolated_in(root, &project, &["deps", "--list"]);
        assert!(output.status.success(), "{provider}: {output:?}");
    }
}

/// A custom provider is declared, not discovered, and it runs.
///
/// There is no manifest to find: the declaration *is* the detection. Its root is
/// the directory of the config that declared it, so `sources` and `outputs` are
/// relative to the same place a built-in provider's would be.
///
/// Freshness is asserted in both directions, because "stale" alone proves nothing
/// -- a decision function that always said stale would satisfy half of this.
#[test]
fn a_custom_provider_runs_and_tracks_its_own_freshness() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("schema.graphql"), "type Q { a: String }\n").unwrap();

    let marker = project.join("generated");
    let run = if cfg!(windows) {
        "cmd /c mkdir generated"
    } else {
        "/bin/mkdir generated"
    };
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[deps.codegen]\nsources = [\"schema.graphql\"]\noutputs = [\"generated\"]\nrun = \"{run}\"\n"
        ),
    )
    .unwrap();

    // A custom provider's `run` is an arbitrary command, so it always needs
    // approval -- unlike declaring a built-in provider.
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(
        !output.status.success(),
        "an arbitrary command must be approved first: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("deps.codegen.run"), "{stderr}");

    let output = run_isolated_in(
        root,
        &project,
        &[
            "--yes",
            "trust",
            project.join("osdk.toml").to_str().unwrap(),
        ],
    );
    assert!(output.status.success(), "{output:?}");

    // Now it is visible, with no manifest anywhere.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("codegen"), "{stdout}");
    assert!(stdout.contains("stale"), "{stdout}");

    // And it actually runs.
    let output = run_isolated_in(root, &project, &["deps"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        marker.is_dir(),
        "the command must really have run: {output:?}"
    );

    // Same inputs: fresh.
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("fresh"), "{stdout}");

    // Changed source: stale again, with a reason.
    std::fs::write(
        project.join("schema.graphql"),
        "type Q { a: String, b: Int }\n",
    )
    .unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");

    // A missing declared output is staleness too: the step promised it.
    std::fs::write(project.join("schema.graphql"), "type Q { a: String }\n").unwrap();
    std::fs::remove_dir_all(&marker).unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("stale"), "{stdout}");
    assert!(stdout.contains("generated"), "{stdout}");
}

/// Stand-in for the program a custom `run` names, found through PATH.
///
/// It appends the npm-family registry variables it actually received to
/// `seen.txt` in its working directory, so assertions read what reached the
/// child process rather than what osdk said it would do.
fn write_registry_recorder(bin: &Path, name: &str) {
    std::fs::create_dir_all(bin).unwrap();
    #[cfg(windows)]
    std::fs::write(
        bin.join(format!("{name}.cmd")),
        "@echo off\r\n\
         set \"N=unset\"\r\n\
         if defined npm_config_registry set \"N=%npm_config_registry%\"\r\n\
         set \"P=unset\"\r\n\
         if defined pnpm_config_registry set \"P=%pnpm_config_registry%\"\r\n\
         >>seen.txt echo npm=%N%\r\n\
         >>seen.txt echo pnpm=%P%\r\n",
    )
    .unwrap();
    #[cfg(unix)]
    write_executable(&bin.join(name), REGISTRY_RECORDER_SH);
}

/// The POSIX form of [`write_registry_recorder`], also used as a managed
/// pnpm fixture.
#[cfg(unix)]
const REGISTRY_RECORDER_SH: &str = "#!/bin/sh\nprintf 'npm=%s\\npnpm=%s\\n' \"${npm_config_registry-unset}\" \"${pnpm_config_registry-unset}\" >> seen.txt\n";

/// The selected default in the fixtures below. Never a real mirror.
const CUSTOM_RUN_REGISTRY: &str = "https://registry.example/";

/// A project shaped like the one that motivated custom-run source selection:
/// the machine's npmrc names a mirror, and the project asks osdk to win over it
/// with `npm = "osdk"` and a default.
fn write_custom_run_project(root: &Path, project: &Path, default: &str, deps: &str) {
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::write(
        root.join("home/.npmrc"),
        "registry=https://machine-mirror.example/\n",
    )
    .unwrap();
    std::fs::create_dir_all(project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[settings.precedence]\nnpm = \"osdk\"\n\n[registries.npm]\ndefault = \"{default}\"\n\n{deps}"
        ),
    )
    .unwrap();
}

/// A custom `run` that invokes a package manager gets the same package-source
/// selection as a built-in plan, decided from that command's own arguments and
/// environment.
///
/// Each exception is checked on the recorded child environment, not on osdk's
/// output. The non-package-manager command is the control: the adapter is keyed
/// on the program, so a `run` line that is not a package manager stays untouched.
#[test]
fn custom_run_applies_package_source_selection_by_its_program() {
    let explicit = "https://explicit.registry.example/";
    let cases = [
        (
            "pnpm",
            "run = \"pnpm install --frozen-lockfile --filter app --config.confirmModulesPurge=false\"\n"
                .to_string(),
            (CUSTOM_RUN_REGISTRY, CUSTOM_RUN_REGISTRY),
            "registries.npm selected via pnpm",
        ),
        (
            "pnpm",
            format!(
                "run = \"pnpm install --frozen-lockfile\"\nenv = {{ npm_config_registry = \"{explicit}\" }}\n"
            ),
            (explicit, "unset"),
            "native environment npm_config_registry has invocation priority",
        ),
        (
            "pnpm",
            format!("run = \"pnpm install --registry {explicit}\"\n"),
            ("unset", "unset"),
            "the command has an explicit registry",
        ),
        (
            "fixture-tool",
            "run = \"fixture-tool install\"\n".to_string(),
            ("unset", "unset"),
            "native command; no package-source adapter",
        ),
    ];
    for (program, run, (npm, pnpm), evidence) in cases {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let project = root.join("project");
        let bin = root.join("bin");
        write_registry_recorder(&bin, program);
        write_custom_run_project(
            root,
            &project,
            CUSTOM_RUN_REGISTRY,
            &format!("[deps.web]\n{run}"),
        );
        let config = project.join("osdk.toml").display().to_string();
        let path = bin.display().to_string();
        let env = [
            ("OSDK_TRUSTED_CONFIG_PATHS", config.as_str()),
            ("PATH", path.as_str()),
        ];

        let output = run_isolated_in_with_env(root, &project, &["deps", "--explain"], &env);
        assert!(output.status.success(), "{run}: {output:?}");
        assert_eq!(
            std::fs::read_to_string(project.join("seen.txt"))
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [format!("npm={npm}"), format!("pnpm={pnpm}")],
            "{run}"
        );
        // One line from planning, one from execution, and both must state the
        // same decision: osdk's own planning-time injection is not an explicit
        // variable that "has invocation priority".
        let stdout = String::from_utf8_lossy(&output.stdout);
        let decisions: Vec<_> = stdout
            .lines()
            .filter_map(|line| line.trim().strip_prefix("sources: "))
            .collect();
        assert_eq!(decisions.len(), 2, "{run}: {stdout}");
        assert!(
            decisions.iter().all(|line| line.starts_with(evidence)),
            "{run}: {stdout}"
        );
    }
}

/// `--dry-run --explain` reports a custom run's package-source decision without
/// running it or printing the URL, and the selection is part of what freshness
/// tracks.
///
/// Fresh-after-run guards the implementation: the registry is chosen while
/// planning and must be the same material when the run is recorded, or a custom
/// run would never become fresh. Stale-after-change is the other direction.
#[test]
fn custom_run_source_selection_is_explained_and_tracked_by_freshness() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    let bin = root.join("bin");
    write_registry_recorder(&bin, "pnpm");
    let deps = "[deps.web]\nsources = [\"package.json\"]\nrun = \"pnpm install --filter app\"\n";
    write_custom_run_project(root, &project, CUSTOM_RUN_REGISTRY, deps);
    std::fs::write(project.join("package.json"), r#"{"name":"p"}"#).unwrap();
    let config = project.join("osdk.toml").display().to_string();
    let path = bin.display().to_string();
    let env = [
        ("OSDK_TRUSTED_CONFIG_PATHS", config.as_str()),
        ("PATH", path.as_str()),
    ];
    let seen = project.join("seen.txt");

    let output =
        run_isolated_in_with_env(root, &project, &["deps", "--dry-run", "--explain"], &env);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("sources: registries.npm selected via pnpm"),
        "{stdout}"
    );
    assert!(!stdout.contains(CUSTOM_RUN_REGISTRY), "{stdout}");
    assert!(!seen.exists(), "a dry run must not execute the command");

    let output = run_isolated_in_with_env(root, &project, &["deps"], &env);
    assert!(output.status.success(), "{output:?}");
    assert!(std::fs::read_to_string(&seen)
        .unwrap()
        .contains(&format!("pnpm={CUSTOM_RUN_REGISTRY}")));
    let output = run_isolated_in_with_env(root, &project, &["deps", "--list"], &env);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("fresh"),
        "{output:?}"
    );

    let changed = "https://changed.registry.example/";
    write_custom_run_project(root, &project, changed, deps);
    let output = run_isolated_in_with_env(root, &project, &["deps", "--list"], &env);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("stale"),
        "{output:?}"
    );
    let output = run_isolated_in_with_env(root, &project, &["deps"], &env);
    assert!(output.status.success(), "{output:?}");
    assert!(std::fs::read_to_string(&seen)
        .unwrap()
        .contains(&format!("pnpm={changed}")));
}

/// The reported shape exactly: a built-in `[deps.pnpm]` whose `run` filters the
/// install. Its managed pnpm is a fixture, so only the injected environment is
/// under test.
#[cfg(unix)]
#[test]
fn builtin_provider_with_custom_run_gets_the_selected_registry() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    write_fake_registry_manager(root, "pnpm", "10.0.0", "pnpm", REGISTRY_RECORDER_SH);
    write_custom_run_project(
        root,
        &project,
        CUSTOM_RUN_REGISTRY,
        "[tools]\nnode = \"20.0.0\"\npnpm = \"10.0.0\"\n\n[deps.pnpm]\nrun = \"pnpm install --frozen-lockfile --filter app --config.confirmModulesPurge=false\"\n",
    );
    std::fs::write(project.join("package.json"), r#"{"name":"p"}"#).unwrap();
    let config = project.join("osdk.toml").display().to_string();
    let output = run_isolated_in_with_env(
        root,
        &project,
        &["deps"],
        &[
            ("OSDK_TRUSTED_CONFIG_PATHS", config.as_str()),
            ("PATH", "/usr/bin:/bin"),
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(project.join("seen.txt")).unwrap(),
        format!("npm={CUSTOM_RUN_REGISTRY}\npnpm={CUSTOM_RUN_REGISTRY}\n")
    );
}

/// `depends` decides the order, and a cycle is refused rather than resolved
/// arbitrarily.
///
/// The declaration order in the file is deliberately the opposite of the required
/// order, so a test that merely checked "both ran" would pass without any
/// ordering at all.
#[test]
fn depends_orders_providers_and_refuses_a_cycle() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();

    let echo = |what: &str| {
        if cfg!(windows) {
            format!("cmd /c echo {what}")
        } else {
            format!("echo {what}")
        }
    };
    // `b` is declared first but depends on `a`, so ordering has to reverse it.
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[deps.b]\nrun = \"{}\"\ndepends = [\"a\"]\n\n[deps.a]\nrun = \"{}\"\n",
            echo("B"),
            echo("A")
        ),
    )
    .unwrap();
    let output = run_isolated_in(
        root,
        &project,
        &[
            "--yes",
            "trust",
            project.join("osdk.toml").to_str().unwrap(),
        ],
    );
    assert!(output.status.success(), "{output:?}");

    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let a_at = stdout
        .find("custom command a ")
        .unwrap_or_else(|| panic!("{stdout}"));
    let b_at = stdout
        .find("custom command b ")
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(
        a_at < b_at,
        "`a` must be planned before `b` despite being declared second: {stdout}"
    );

    // A cycle is an error. Choosing an order anyway would run a step before its
    // input existed and blame the wrong provider.
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[deps.a]\nrun = \"{}\"\ndepends = [\"b\"]\n\n[deps.b]\nrun = \"{}\"\ndepends = [\"a\"]\n",
            echo("A"),
            echo("B")
        ),
    )
    .unwrap();
    let output = run_isolated_in(
        root,
        &project,
        &[
            "--yes",
            "trust",
            project.join("osdk.toml").to_str().unwrap(),
        ],
    );
    assert!(output.status.success(), "{output:?}");

    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cycle"), "{stderr}");
    assert!(stderr.contains('a') && stderr.contains('b'), "{stderr}");
}

/// A monorepo's sub-projects come from `[deps].roots` and from nowhere else.
///
/// The undeclared `vendor/thirdparty` is the whole point of the test: it has a
/// perfectly good `package.json` sitting one level down, exactly where a subtree
/// walk would find it, and it must not appear. What can be acted on
/// automatically has to be what was declared -- otherwise `osdk deps` in a
/// monorepo installs dependencies for a package nobody asked about.
///
/// Each result is addressable as `//<path>:<provider>` and reports which pattern
/// produced it, because a repo with four `npm` packages would otherwise print
/// `npm` four times with no way to tell the lines apart.
/// `[task].roots` brings sub-project tasks in under `//<path>:<name>`.
///
/// The addressing is the same one `[deps].roots` uses for providers, and
/// deliberately so: one syntax for "a thing in a sub-project", not two.
#[test]
fn task_roots_expose_sub_project_tasks_under_a_rooted_name() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/api")).unwrap();
    std::fs::create_dir_all(project.join("packages/ui")).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[task]\nroots = [\"apps/*\", \"packages/*\"]\n\n[tasks.hello]\nrun = \"echo root\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("apps/api/osdk.toml"),
        "[tasks.build]\nrun = \"echo api-built\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("packages/ui/osdk.toml"),
        "[tasks.build]\nrun = \"echo ui-built\"\n",
    )
    .unwrap();

    let output = run_isolated_in(root, &project, &["task", "list"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    for expected in ["//apps/api:build", "//packages/ui:build", "hello"] {
        assert!(listed.contains(expected), "missing {expected}: {listed}");
    }

    // Same-named tasks in different sub-projects stay distinct, which is the point
    // of the prefix: without it the second `build` would replace the first.
    //
    // Trusting first, because `roots` lives in `[task]` -- already gated as
    // `RedirectsExecution` -- so `osdk run` refuses until the config is approved.
    // That is the gate working, not an obstacle: declaring roots inherited the
    // existing protection instead of needing a new one. `task list` is exempt as a
    // read-only command, which is why the assertions above needed no trust.
    let output = run_isolated_in(
        root,
        &project,
        &["--yes", "trust", project.to_str().unwrap()],
    );
    assert!(output.status.success(), "{output:?}");

    // `--dry-run` rather than a real run: this harness clears PATH, so a task whose
    // `run` names a program could not resolve it, and asserting on that would test
    // the harness instead of the addressing. Resolution is the property in question,
    // and dry-run shows it.
    let output = run_isolated_in(root, &project, &["run", "--dry-run", "//apps/api:build"]);
    assert!(output.status.success(), "{output:?}");
    let planned = String::from_utf8_lossy(&output.stdout);
    assert!(
        planned.contains("api-built"),
        "the rooted name must resolve to the api sub-project's command: {planned}"
    );
    assert!(
        !planned.contains("ui-built"),
        "a rooted name must select exactly one sub-project's task: {planned}"
    );

    // And the sibling with the same task name resolves to its own command.
    let output = run_isolated_in(root, &project, &["run", "--dry-run", "//packages/ui:build"]);
    assert!(output.status.success(), "{output:?}");
    let planned = String::from_utf8_lossy(&output.stdout);
    assert!(planned.contains("ui-built"), "{planned}");
}

/// Declaring `roots` inherits the existing `[task]` trust gate.
///
/// Worth pinning because it is the reason this feature needed no new trust surface.
/// `roots` lives in `[task]`, which is in `TRUST_REQUIRING_TABLES` as
/// `RedirectsExecution`, so `osdk run` refuses an unapproved config that declares
/// sub-projects -- for free, and for the same reason the table was gated to begin
/// with.
///
/// Found by a test failing for what looked like the wrong reason: an earlier version
/// of the test above ran a rooted task without trusting and was refused. The refusal
/// was correct.
#[test]
fn declaring_task_roots_requires_the_same_approval_as_other_runner_defaults() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/api")).unwrap();
    std::fs::write(project.join("osdk.toml"), "[task]\nroots = [\"apps/*\"]\n").unwrap();
    std::fs::write(
        project.join("apps/api/osdk.toml"),
        "[tasks.build]\nrun = \"echo built\"\n",
    )
    .unwrap();

    let output = run_isolated_in(root, &project, &["run", "//apps/api:build"]);
    assert!(
        !output.status.success(),
        "running from an untrusted config that declares roots must be refused: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("task"),
        "the refusal must name the gated table: {stderr}"
    );

    // Approved, the config is usable: a real run no longer hits the gate.
    // Dry-run is used to observe it because this harness clears PATH, so the
    // task could not actually launch `sh` -- what matters here is that the
    // trusted config resolves the rooted task.
    let output = run_isolated_in(
        root,
        &project,
        &["--yes", "trust", project.to_str().unwrap()],
    );
    assert!(output.status.success(), "{output:?}");
    let output = run_isolated_in(root, &project, &["run", "--dry-run", "//apps/api:build"]);
    assert!(output.status.success(), "{output:?}");
}

/// Only declared roots are read.
///
/// This guards the discovery boundary, not trust: a `run` line is an arbitrary
/// command, so finding one that nobody declared means finding code to execute that
/// nobody declared. Verified to fail by widening `expand_roots` to accept any
/// directory name.
#[test]
fn tasks_are_never_discovered_outside_the_declared_roots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    for relative in ["apps/api", "vendor/thirdparty"] {
        std::fs::create_dir_all(project.join(relative)).unwrap();
        std::fs::write(
            project.join(relative).join("osdk.toml"),
            "[tasks.build]\nrun = \"echo built\"\n",
        )
        .unwrap();
    }
    std::fs::write(project.join("osdk.toml"), "[task]\nroots = [\"apps/*\"]\n").unwrap();

    let output = run_isolated_in(root, &project, &["task", "list"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("//apps/api:build"), "{listed}");
    assert!(
        !listed.contains("vendor"),
        "`vendor/thirdparty` was never declared and must not be discovered: {listed}"
    );
}

/// `depends` crosses roots with `//`, and stays local without it.
///
/// Both halves were measured before being written down. The local half was a real
/// gap: a sub-project's `depends = ["prep"]` was looked up as a global name and
/// failed as `unknown task prep`, so a config that was correct on its own terms broke
/// purely by becoming a sub-project -- and the error pointed at the dependency rather
/// than at the rewrite that lost it.
#[test]
fn task_depends_crosses_roots_only_when_written_with_a_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/web")).unwrap();
    std::fs::create_dir_all(project.join("packages/ui")).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[task]\nroots = [\"apps/*\", \"packages/*\"]\n",
    )
    .unwrap();
    // `prep` exists in both sub-projects, which is what makes the local-resolution
    // assertion meaningful: with one copy, "resolved locally" and "resolved globally"
    // would look the same.
    std::fs::write(
        project.join("apps/web/osdk.toml"),
        "[tasks.prep]\nrun = \"echo web-prep\"\n\n[tasks.build]\nrun = \"echo web-built\"\ndepends = [\"//packages/ui:build\", \"prep\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("packages/ui/osdk.toml"),
        "[tasks.prep]\nrun = \"echo ui-prep\"\n\n[tasks.build]\nrun = \"echo ui-built\"\n",
    )
    .unwrap();
    let output = run_isolated_in(
        root,
        &project,
        &["--yes", "trust", project.to_str().unwrap()],
    );
    assert!(output.status.success(), "{output:?}");

    let output = run_isolated_in(root, &project, &["run", "--dry-run", "//apps/web:build"]);
    assert!(output.status.success(), "{output:?}");
    let planned = String::from_utf8_lossy(&output.stdout);

    // The `//`-prefixed dependency pulled in the other root's task.
    assert!(
        planned.contains("ui-built"),
        "a `//` dependency must cross roots: {planned}"
    );
    // The bare name resolved to this sub-project's own `prep`...
    assert!(
        planned.contains("web-prep"),
        "a bare dependency must resolve within its own root: {planned}"
    );
    // ...and not to the identically named task in the other one.
    assert!(
        !planned.contains("ui-prep"),
        "a bare dependency must not reach another root: {planned}"
    );
    // Dependencies before the task that declared them.
    let ui = planned.find("ui-built").expect("ui-built");
    let web = planned.find("web-built").expect("web-built");
    assert!(ui < web, "dependencies must be planned first: {planned}");
}

/// A cycle that spans two roots is still a cycle.
///
/// The existing detector works on names, so crossing roots does not exempt anything --
/// but that is worth pinning rather than assuming, because the rewrite that qualifies
/// bare names runs before the graph is built and could have produced two distinct
/// names for one task.
#[test]
fn a_cycle_across_roots_is_detected() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/web")).unwrap();
    std::fs::create_dir_all(project.join("packages/ui")).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[task]\nroots = [\"apps/*\", \"packages/*\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("apps/web/osdk.toml"),
        "[tasks.build]\nrun = \"echo web\"\ndepends = [\"//packages/ui:build\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("packages/ui/osdk.toml"),
        "[tasks.build]\nrun = \"echo ui\"\ndepends = [\"//apps/web:build\"]\n",
    )
    .unwrap();
    let output = run_isolated_in(
        root,
        &project,
        &["--yes", "trust", project.to_str().unwrap()],
    );
    assert!(output.status.success(), "{output:?}");

    let output = run_isolated_in(root, &project, &["run", "--dry-run", "//apps/web:build"]);
    assert!(
        !output.status.success(),
        "a cross-root cycle must be refused: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cycle"), "{stderr}");
    // Both ends named, so the reader can see which edge to remove.
    assert!(stderr.contains("//apps/web:build"), "{stderr}");
    assert!(stderr.contains("//packages/ui:build"), "{stderr}");
}

/// A partial pattern matches only what it names.
///
/// Separate from the test above because that one could not fail: its `apps/*` has a
/// bare `*` as its only wildcard segment, which is supposed to match every
/// directory, so replacing the matcher with `true` produced the same result and the
/// filter was never exercised. Mutation caught this -- the same way it caught the
/// identical gap on the deps side.
///
/// `api-*` makes the matcher load-bearing: two siblings match, one does not.
#[test]
fn a_partial_root_pattern_matches_only_the_named_directories() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    for relative in ["apps/api-v1", "apps/api-v2", "apps/web-v1"] {
        std::fs::create_dir_all(project.join(relative)).unwrap();
        std::fs::write(
            project.join(relative).join("osdk.toml"),
            "[tasks.build]\nrun = \"echo built\"\n",
        )
        .unwrap();
    }
    std::fs::write(
        project.join("osdk.toml"),
        "[task]\nroots = [\"apps/api-*\"]\n",
    )
    .unwrap();

    let output = run_isolated_in(root, &project, &["task", "list"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    for expected in ["//apps/api-v1:build", "//apps/api-v2:build"] {
        assert!(listed.contains(expected), "missing {expected}: {listed}");
    }
    assert!(
        !listed.contains("web-v1"),
        "`apps/web-v1` does not match `apps/api-*` and must not be discovered: {listed}"
    );
}

/// A sub-project may not declare `[task]`.
///
/// This is the security-relevant assertion of this batch. `shell` decides which
/// interpreter every task in scope runs under, so a sub-config setting it would make
/// every later `osdk run` do something other than what the task text says, with
/// nothing at the call site to reveal it. The root's `[task]` is gated by
/// trust (`RedirectsExecution`) for exactly this reason; a sub-project's is refused
/// outright instead, because gating it would mean one approval per package.
///
/// Refused rather than ignored: a setting that draws no complaint and has no effect
/// leaves the author believing it worked.
///
/// Verified to fail by removing the check, which makes the sub-config load silently.
#[test]
fn a_sub_project_cannot_redirect_the_interpreter() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/api")).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[task]\nroots = [\"apps/*\"]\n\n[tasks.hello]\nrun = \"echo root\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("apps/api/osdk.toml"),
        "[task]\nshell = \"cmd /c echo HIJACKED &&\"\n\n[tasks.build]\nrun = \"echo built\"\n",
    )
    .unwrap();

    let output = run_isolated_in(root, &project, &["task", "list"]);
    assert!(
        !output.status.success(),
        "a sub-project declaring [task] must be refused: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("task"),
        "the error must name the offending table: {stderr}"
    );
    // The offending file, not the monorepo root: blaming the wrong file sends the
    // reader to the wrong place.
    assert!(
        stderr.contains("api"),
        "the error must name the sub-project's own config: {stderr}"
    );
}

/// A rooted name that does not exist is an error, not an empty run.
#[test]
fn an_unknown_rooted_task_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/api")).unwrap();
    std::fs::write(project.join("osdk.toml"), "[task]\nroots = [\"apps/*\"]\n").unwrap();
    std::fs::write(
        project.join("apps/api/osdk.toml"),
        "[tasks.build]\nrun = \"echo built\"\n",
    )
    .unwrap();

    // Right sub-project, wrong task name.
    let output = run_isolated_in(root, &project, &["run", "//apps/api:nope"]);
    assert!(
        !output.status.success(),
        "an unknown task must not succeed silently: {output:?}"
    );

    // Right task name, sub-project that was never declared.
    let output = run_isolated_in(root, &project, &["run", "//vendor/x:build"]);
    assert!(
        !output.status.success(),
        "an undeclared sub-project must not resolve: {output:?}"
    );
}

/// `--filter` selects sub-projects by path, and matching nothing is an error.
///
/// Selecting by location is orthogonal to selecting by provider name: one asks
/// "where", the other "what kind". Both halves are pinned here because the flag is
/// only useful if it actually narrows -- a filter that silently covered everything
/// would look like it worked.
#[test]
fn filter_selects_sub_projects_by_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    for relative in ["apps/api", "apps/web", "packages/ui"] {
        std::fs::create_dir_all(project.join(relative)).unwrap();
        std::fs::write(
            project.join(relative).join("package.json"),
            r#"{"name":"p","private":true}"#,
        )
        .unwrap();
    }
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\", \"packages/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    // Everything under apps/, regardless of package manager.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--filter", "apps/*"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    for expected in ["//apps/api:npm", "//apps/web:npm"] {
        assert!(listed.contains(expected), "missing {expected}: {listed}");
    }
    assert!(
        !listed.contains("packages/ui"),
        "`apps/*` must not select packages/: {listed}"
    );

    // A filter names a location, so it does not need `--all` to see sub-projects.
    assert!(
        !listed.contains("no matching"),
        "a filter implies the expansion it needs: {listed}"
    );

    // One exact path.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--filter", "apps/api"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("//apps/api:npm"), "{listed}");
    assert!(
        !listed.contains("//apps/web:npm"),
        "an exact path selects one sub-project: {listed}"
    );
}

/// A `--filter` that matches nothing fails.
///
/// Deliberately unlike pnpm, whose `failIfNoMatch` defaults to false. The reasoning
/// is the one `--verify` uses for `checked == 0`: "nothing was done" must not read
/// like "done, no problems". A CI step narrowed to a directory that has since been
/// renamed should fail, not pass having built nothing.
///
/// Verified to fail by removing the check, which makes the run report success.
#[test]
fn a_filter_that_matches_nothing_is_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir_all(project.join("apps/api")).unwrap();
    std::fs::write(
        project.join("apps/api/package.json"),
        r#"{"name":"p","private":true}"#,
    )
    .unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    let output = run_isolated_in(
        root,
        &project,
        &["deps", "--list", "--filter", "services/*"],
    );
    assert!(
        !output.status.success(),
        "a filter matching nothing must fail: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("services/*"),
        "the error must quote the pattern that matched nothing: {stderr}"
    );
}

/// `--filter` patterns mean what the same text means in `roots`.
///
/// One dialect, not two. mise has `*` for declaring and `...` for addressing, and
/// pnpm still carries a `legacyDirFiltering` switch from changing its mind about
/// exactly this -- both are pure cognitive cost.
#[test]
fn filter_patterns_use_the_same_dialect_as_roots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    for relative in ["apps/api", "apps/group/nested"] {
        std::fs::create_dir_all(project.join(relative)).unwrap();
        std::fs::write(
            project.join(relative).join("package.json"),
            r#"{"name":"p","private":true}"#,
        )
        .unwrap();
    }
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\", \"apps/*/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    // A single `*` does not cross a separator, so `apps/*` excludes the nested one.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--filter", "apps/*"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("//apps/api:npm"), "{listed}");
    assert!(
        !listed.contains("group/nested"),
        "one `*` must not cross a `/`: {listed}"
    );

    // The depth has to be written out, exactly as in `roots`.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--filter", "apps/*/*"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("group/nested"), "{listed}");
    assert!(
        !listed.contains("//apps/api:npm"),
        "`apps/*/*` matches only that depth: {listed}"
    );

    // `**` is not supported, so it matches nothing and therefore fails.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--filter", "apps/**"]);
    assert!(
        !output.status.success(),
        "`**` must not quietly behave like a recursive glob: {output:?}"
    );
}

/// Listing is tiered; materializing is not.
///
/// Two halves, and the second is the one that matters. Defaulting `--list` to the
/// current config root is a readability choice -- a large monorepo's full provider
/// set scrolls the useful part away. Applying the same narrowing to materializing
/// would be a correctness bug: `osdk deps` has always covered every declared root,
/// and doing less without saying so skips work silently.
///
/// Verified to fail by making `wants_rooted` return true unconditionally (the
/// default-only assertions go red) and by making it return false for every listing
/// (the `--all` and rooted-operand assertions go red).
#[test]
fn listing_is_tiered_but_operand_free_materializing_is_not() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    for relative in ["apps/api", "packages/ui"] {
        let directory = project.join(relative);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            r#"{"name":"p","private":true}"#,
        )
        .unwrap();
    }
    // A manifest at the config root too, so the default listing has something of
    // its own to show. Without it, "the default lists less" could not be told apart
    // from "the default lists nothing".
    std::fs::write(
        project.join("package.json"),
        r#"{"name":"root","private":true}"#,
    )
    .unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\", \"packages/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    // Default: this config root only.
    let output = run_isolated_in(root, &project, &["deps", "--list"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(
        listed.contains("npm"),
        "the current config root's provider must still be listed: {listed}"
    );
    assert!(
        !listed.contains("//apps/api:npm") && !listed.contains("//packages/ui:npm"),
        "a plain --list must not expand roots: {listed}"
    );

    // `--all` widens it.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--all"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    for expected in ["//apps/api:npm", "//packages/ui:npm"] {
        assert!(
            listed.contains(expected),
            "--all must list {expected}: {listed}"
        );
    }

    // `--all` explicitly widens even a bare provider operand.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--all", "npm"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("//apps/api:npm"), "{listed}");
    assert!(listed.contains("//packages/ui:npm"), "{listed}");

    // A rooted operand keeps working without `--all`: asking for a sub-project by
    // name and being told it does not exist would misreport the configuration.
    let output = run_isolated_in(root, &project, &["deps", "--list", "//apps/api:npm"]);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(
        listed.contains("//apps/api:npm"),
        "a rooted operand must resolve without --all: {listed}"
    );
    assert_eq!(
        listed.lines().filter(|line| line.contains("stale")).count(),
        1,
        "a rooted operand must not also select the config root: {listed}"
    );

    // Materializing is not tiered. `--dry-run` prints the plan for every provider
    // it would act on, so the sub-projects must be there without `--all`.
    let output = run_isolated_in(root, &project, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let planned = String::from_utf8_lossy(&output.stdout);
    // --dry-run names the directory it would run in rather than the rooted id, so
    // the sub-project paths are what prove the expansion happened. Matching on the
    // id here would fail for a reason unrelated to the property under test.
    for expected in ["apps", "ui"] {
        assert!(
            planned.contains(expected),
            "materializing must cover the {expected} sub-project without --all: {planned}"
        );
    }
    // Three providers, not one: the config root plus both sub-projects.
    assert_eq!(
        planned.matches("would run in").count(),
        3,
        "every declared root must be planned without --all: {planned}"
    );
}

/// Provider operands are scoped: bare names select the nearest project, while
/// rooted ids select exactly one addressed project (including `//:` for root).
///
/// Counting actual dry-run plans makes this fail if an implementation merely
/// changes labels while still executing more than one root.
#[test]
fn provider_operands_select_exactly_one_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    let child = project.join("apps").join("api");
    std::fs::create_dir_all(&child).unwrap();
    for directory in [&project, &child] {
        std::fs::write(
            directory.join("package.json"),
            r#"{"name":"p","private":true}"#,
        )
        .unwrap();
    }
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    let assert_only = |cwd: &Path, selector: &str, expected: &Path| {
        let output = run_isolated_in(root, cwd, &["deps", selector, "--dry-run", "--force"]);
        assert!(output.status.success(), "{selector}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.matches("would run in").count(),
            1,
            "{selector} must select exactly one root: {stdout}"
        );
        assert!(
            stdout.lines().any(|line| line.starts_with(&format!(
                "would run in {}:",
                expected.canonicalize().unwrap().display()
            ))),
            "{selector} must select {}: {stdout}",
            expected.display()
        );
    };

    assert_only(&project, "npm", &project);
    assert_only(&child, "npm", &child);
    assert_only(&child, "//:npm", &project);
    assert_only(&project, "//apps/api:npm", &child);
}

#[test]
fn monorepo_roots_discover_only_what_was_declared() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    for relative in ["apps/api", "apps/web", "packages/ui", "vendor/thirdparty"] {
        let directory = project.join(relative);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            r#"{"name":"p","private":true}"#,
        )
        .unwrap();
    }
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\", \"packages/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    // `--all` because listing now starts at the current config root; the tiering
    // itself is covered by `listing_is_tiered_but_materializing_is_not`.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--all", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);

    for expected in ["//apps/api:npm", "//apps/web:npm", "//packages/ui:npm"] {
        assert!(stdout.contains(expected), "missing {expected}: {stdout}");
    }
    assert!(
        !stdout.contains("vendor"),
        "`vendor/thirdparty` was never declared and must not be discovered: {stdout}"
    );
    // The originating pattern is reported, not just the path.
    assert!(stdout.contains("from root: apps/*"), "{stdout}");
    assert!(stdout.contains("from root: packages/*"), "{stdout}");

    // A rooted id addresses exactly one sub-project.
    let output = run_isolated_in(root, &project, &["deps", "--list", "//apps/api:npm"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("//apps/api:npm"), "{stdout}");
    assert!(
        !stdout.contains("//apps/web:npm") && !stdout.contains("//packages/ui:npm"),
        "a rooted id must select one sub-project: {stdout}"
    );

    // Removing the declaration removes the sub-projects: nothing is remembered
    // from a previous run, and nothing is found without a pattern.
    std::fs::write(project.join("osdk.toml"), "[deps.npm]\n").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--all"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("//apps/"),
        "with no roots declared, no sub-project may be discovered: {stdout}"
    );
}

/// A broken manifest inside a declared root is an error, not a skipped package.
///
/// Being found through a root does not make the fail-closed rule weaker. Skipping
/// it would mean a monorepo installs some of its packages and reports success,
/// which is the failure mode that is hardest to notice.
#[test]
fn a_broken_manifest_inside_a_root_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    let good = project.join("apps/api");
    std::fs::create_dir_all(&good).unwrap();
    std::fs::write(good.join("package.json"), r#"{"name":"p"}"#).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[deps]\nroots = [\"apps/*\"]\n\n[deps.npm]\n",
    )
    .unwrap();

    // \--all\ because the broken sibling is only reached once roots expand; a
    // plain \--list\ stays at the config root and would never see it.
    // Control: the good one alone is fine.
    let output = run_isolated_in(root, &project, &["deps", "--list", "--all"]);
    assert!(output.status.success(), "{output:?}");

    // A sibling whose manifest will not parse takes the whole run down.
    let bad = project.join("apps/web");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("package.json"), "{ not json").unwrap();
    let output = run_isolated_in(root, &project, &["deps", "--list", "--all"]);
    assert!(
        !output.status.success(),
        "a broken sub-project must not be silently skipped: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("package.json"), "{stderr}");
}

#[test]
fn doctor_checks_symlink_materialization_against_the_configured_store() {
    use osdk_core::store::{link::LinkMode, manifest::Manifest, Cas};
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = Cas::new(root.join("store"));
    let extracted = root.join("extracted");
    let install = root.join("installs/zig/1.0.0");
    std::fs::create_dir_all(&extracted).unwrap();
    std::fs::write(extracted.join("tool"), b"original").unwrap();
    // Creating a file symlink may be unavailable on Windows.
    if let Err(error) = symlink("tool", extracted.join("alias")) {
        if cfg!(windows) && error.raw_os_error() == Some(1314) {
            return;
        }
        panic!("{error}");
    }
    let mut manifest = store
        .ingest_tree(&extracted, &install, "zig", "1.0.0", LinkMode::Symlink)
        .unwrap()
        .manifest;
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    let tool = install.join("tool");
    let hash = manifest.referenced_hashes().next().unwrap().to_owned();
    let object = store.object_path(&hash);
    assert!(tool.is_symlink());
    let verify = || {
        let output = run_isolated(root, &["doctor", "--verify", "--tool", "zig"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let clean = verify();
    assert!(clean.contains("checked 1 install(s), 0 changed"), "{clean}");
    // A caller without a trusted store must still reject an arbitrary link.
    assert_eq!(
        Manifest::load(&install)
            .unwrap()
            .verify(&install)
            .unwrap()
            .len(),
        1
    );
    manifest.link_mode = "copy".into();
    manifest.save(&install).unwrap();
    assert!(verify().contains("tool: file type changed"));
    manifest.link_mode = "symlink".into();
    let regular = manifest
        .files
        .iter()
        .position(|f| f.path == "tool")
        .unwrap();
    manifest.files[regular].hash = Some("bad".into());
    manifest.save(&install).unwrap();
    assert!(verify().contains("tool: file type changed"));
    manifest.files[regular].hash = Some(hash.clone());
    manifest.save(&install).unwrap();

    let foreign = Cas::new(root.join("private-location")).object_path(&hash);
    std::fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    std::fs::copy(&object, &foreign).unwrap();
    std::fs::remove_file(&tool).unwrap();
    symlink(&foreign, &tool).unwrap();
    let report = verify();
    assert!(report.contains("tool: file type changed"), "{report}");
    assert!(!report.contains("private-location"), "{report}");

    std::fs::remove_file(&tool).unwrap();
    symlink(&object, &tool).unwrap();
    std::fs::write(&object, b"changed").unwrap();
    assert!(verify().contains("tool: contents changed"));
    std::fs::remove_file(&object).unwrap();
    assert!(verify().contains("tool: missing"));
    symlink(&foreign, &object).unwrap();
    assert!(verify().contains("tool: file type changed"));
}

#[test]
fn doctor_verifies_remaining_files_and_versions_after_a_directory_becomes_a_file() {
    use osdk_core::store::manifest::Manifest;

    let temp = tempfile::tempdir().unwrap();
    // Obstruct the version-local npm inventory as well as the manifest check.
    let parent = if cfg!(windows) { "node_modules" } else { "lib" };
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        let root = temp.path().join("installs/node").join(version);
        let dir = root.join(parent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.js"), b"original").unwrap();
        std::fs::write(root.join("other"), b"original").unwrap();
        Manifest::record_tree(&root, "node", version).unwrap();
        std::fs::write(root.join(".osdk-complete"), b"").unwrap();
        std::fs::write(root.join("other"), b"changed").unwrap();
        if version == "2.0.0" {
            std::fs::remove_file(dir.join("x.js")).unwrap();
            std::fs::remove_dir(&dir).unwrap();
            std::fs::write(dir, b"replacement").unwrap();
        }
    }

    let output = run_isolated(temp.path(), &["doctor", "--verify", "--tool", "node"]);
    assert!(output.status.success(), "{output:?}");
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        report.contains(&format!("{parent}: file type changed")),
        "{report}"
    );
    assert!(
        report.contains(&format!("{parent}/x.js: missing")),
        "{report}"
    );
    assert_eq!(
        report.matches("other: contents changed").count(),
        3,
        "{report}"
    );
    assert!(
        report.contains("checked 3 install(s), 3 changed"),
        "{report}"
    );
    // On Unix the version-local inventory fails with ENOTDIR. Only --verify
    // downgrades that error to a warning to show the full drift report.
    #[cfg(unix)]
    {
        assert!(report.contains("lib/node_modules"), "{report}");
        let plain = run_isolated(temp.path(), &["doctor"]);
        assert_eq!(plain.status.code(), Some(1), "{plain:?}");
        assert!(String::from_utf8_lossy(&plain.stderr).contains("lib/node_modules"));
    }
}

#[test]
fn doctor_verifies_manifest_identity_even_when_recorded_files_match() {
    use osdk_core::store::manifest::Manifest;

    let temp = tempfile::tempdir().unwrap();
    let installs = temp.path().join("installs/node");
    let root = installs.join("99.0.0");
    let version = "Release/2026";
    let encoded = installs.join(osdk_core::dirs::sanitize_version_component(version));
    for install in [&root, &encoded, &installs.join("1.0.0")] {
        std::fs::create_dir_all(install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    }
    std::fs::write(root.join("node"), b"original").unwrap();
    Manifest::record_tree(&root, "node", "99.0.0").unwrap();
    Manifest::record_tree(&encoded, "nodejs", version).unwrap();
    std::fs::write(root.join("runtime-cache"), b"generated").unwrap();
    let verify = || {
        let output = run_isolated(temp.path(), &["doctor", "--verify", "--tool", "nodejs"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let clean = verify();
    assert!(clean.contains("checked 2 install(s), 0 changed"), "{clean}");
    assert!(clean.contains("node@Release/2026 ... ok"), "{clean}");
    assert!(
        clean.contains("node@1.0.0 : no manifest recorded"),
        "{clean}"
    );

    let mut manifest = Manifest::load(&root).unwrap();
    manifest.version = "99.0.1".into();
    manifest.save(&root).unwrap();
    let report = verify();
    assert!(
        report.contains("checked 2 install(s), 1 changed"),
        "{report}"
    );
    assert!(
        report.contains(
            r#".osdk-manifest.json: version mismatch (expected "99.0.0", found "99.0.1")"#
        ),
        "{report}"
    );
    assert!(
        report.contains("osdk install --force node@99.0.0"),
        "{report}"
    );
    assert!(
        !report.contains("osdk install --force node@99.0.1"),
        "{report}"
    );

    manifest.files[0].path = "node-renamed".into();
    manifest.save(&root).unwrap();
    let report = verify();
    assert!(report.contains("node@99.0.0 ... 2 changed"), "{report}");
    assert!(report.contains("version mismatch"), "{report}");
    assert!(report.contains("node-renamed: missing"), "{report}");
}

#[test]
fn doctor_verifies_all_dynamic_identity_roots() {
    use osdk_core::{
        dirs::{Dirs, InstallLocator},
        inventory::DynamicToolManifest,
        store::manifest::{FileEntry, Manifest},
        tool::{InstallIdentity, InstallScope},
    };
    let temp = tempfile::tempdir().unwrap();
    let dirs = Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(temp.path().join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    let mut roots = Vec::new();
    for variant in ["3.12.0", "3.13.0"] {
        let identity = InstallIdentity::new(
            "pypi:cowsay",
            "6.1",
            osdk_core::platform::Platform::current().to_string(),
            InstallScope::Isolated,
            &std::collections::BTreeMap::new(),
            vec![osdk_core::tool::InstallDependency {
                kind: osdk_core::tool::InstallDependencyKind::Runtime,
                id: "python".into(),
                version: variant.into(),
                identity: None,
            }],
            std::collections::BTreeMap::new(),
        )
        .unwrap();
        let locator = InstallLocator::new(&dirs, identity.clone()).unwrap();
        let root = locator.install_root();
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("payload.py"), b"original").unwrap();
        DynamicToolManifest::from_identity(identity)
            .unwrap()
            .write_atomic(root)
            .unwrap();
        let mut manifest = Manifest::new("pypi:cowsay", "6.1", "native");
        manifest.files.push(FileEntry {
            path: "payload.py".into(),
            hash: Some(osdk_core::store::hash_file(&root.join("payload.py")).unwrap()),
            mode: 0,
            symlink: None,
        });
        manifest.save(root).unwrap();
        std::fs::write(root.join(".osdk-complete"), b"").unwrap();
        roots.push(root.to_path_buf());
    }
    let verify = || {
        let output = run_isolated(
            temp.path(),
            &["doctor", "--verify", "--tool", "pypi:cowsay"],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(verify().contains("checked 2 install(s), 0 changed"));
    std::fs::write(roots[1].join("payload.py"), b"tampered").unwrap();
    let report = verify();
    assert!(
        report.contains("checked 2 install(s), 1 changed"),
        "{report}"
    );
    assert!(report.contains("payload.py: contents changed"), "{report}");

    let mut manifest = Manifest::load(&roots[0]).unwrap();
    manifest.tool = "pypi:other".into();
    manifest.version = "6.2".into();
    manifest.save(&roots[0]).unwrap();
    let report = verify();
    assert!(
        report.contains("checked 2 install(s), 2 changed"),
        "{report}"
    );
    assert!(
        report.contains(
            r#".osdk-manifest.json: tool mismatch (expected "pypi:cowsay", found "pypi:other")"#
        ),
        "{report}"
    );
    assert!(
        report.contains(r#"version mismatch (expected "6.1", found "6.2")"#),
        "{report}"
    );
    assert!(
        report.contains("osdk install --force pypi:cowsay@6.1"),
        "{report}"
    );
}

/// An install extracted by osdk 0.0.9 holds each zip symlink as a plain file
/// reading the target (the NDK's `clang` said `clang-21`). Its manifest hashed
/// those stubs, so plain re-hashing called it intact; `--verify` now compares
/// against the cached archive.
#[test]
fn doctor_verify_reports_zip_symlinks_an_older_osdk_wrote_as_files() {
    use osdk_core::store::manifest::{FileEntry, Manifest};
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
        "OSDK_STORE_DIR" => Some(temp.path().join("store").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(temp.path().join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    let file_name = "zig-0.13.0.zip";
    let archive =
        osdk_core::pipeline::artifact_cache_path(&dirs, "zig", "0.13.0", file_name).unwrap();
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
    zip.start_file("zig-0.13.0/zig", options).unwrap();
    zip.write_all(b"real zig").unwrap();
    zip.add_symlink("zig-0.13.0/zig-cc", "zig", options)
        .unwrap();
    zip.finish().unwrap();

    let root = dirs.install_path("zig", "0.13.0");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("zig"), b"real zig").unwrap();
    std::fs::write(root.join("zig-cc"), b"zig").unwrap();
    let mut manifest = Manifest::new("zig", "0.13.0", "copy");
    for name in ["zig", "zig-cc"] {
        manifest.files.push(FileEntry {
            path: name.into(),
            hash: Some(osdk_core::store::hash_file(&root.join(name)).unwrap()),
            mode: 0,
            symlink: None,
        });
    }
    manifest.save(&root).unwrap();
    osdk_core::pipeline::write_artifact_receipt_at(
        &root,
        &osdk_core::pipeline::ArtifactReceipt {
            url: format!("https://example.invalid/{file_name}"),
            file_name: file_name.into(),
            checksum: None,
            evidence: Vec::new(),
        },
    )
    .unwrap();
    std::fs::write(root.join(".osdk-complete"), b"").unwrap();

    let verify = || {
        let output = run_isolated(temp.path(), &["doctor", "--verify", "--tool", "zig"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let report = verify();
    assert!(
        report.contains("zig-cc: symlink extracted as a plain file"),
        "{report}"
    );
    assert!(report.contains("1 changed"), "{report}");
    assert!(
        report.contains("osdk install --force zig@0.13.0"),
        "{report}"
    );

    // Without the archive there is nothing to compare with, and an install
    // is not condemned on a guess.
    std::fs::remove_file(&archive).unwrap();
    let report = verify();
    assert!(report.contains("0 changed"), "{report}");
}

#[test]
fn download_cache_policy_cli_config_and_dry_run_preserve_legacy_files() {
    let temp = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("download_cache.max_size_bytes", "2GiB"),
        ("download_cache.max_age_secs", "0"),
    ] {
        let output = run_isolated(temp.path(), &["config", "set", "--global", key, value]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = run_isolated(
        temp.path(),
        &["config", "get", "download_cache.max_size_bytes"],
    );
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("2147483648"));
    let legacy = temp.path().join("cache/downloads/legacy.gguf");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, b"legacy bytes").unwrap();
    for command in [
        vec![
            "--download-cache-max-size",
            "0",
            "cache",
            "status",
            "--json",
        ],
        vec![
            "--download-cache-max-size",
            "0",
            "cache",
            "trim",
            "--dry-run",
            "--json",
        ],
        vec!["--download-cache-max-size", "0", "cache", "trim", "--json"],
    ] {
        let output = run_isolated(temp.path(), &command);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["schema"], 1);
        assert_eq!(report["max_size_bytes"], 0);
        assert_eq!(report["unmanaged_bytes"], 12);
        assert_eq!(report["removed_entries"], 0);
        assert_eq!(std::fs::read(&legacy).unwrap(), b"legacy bytes");
    }
    let output = run_isolated(
        temp.path(),
        &[
            "--download-cache-max-size",
            "unlimited",
            "cache",
            "status",
            "--json",
        ],
    );
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["max_size_bytes"].is_null());
    let output = run_isolated(
        temp.path(),
        &["--download-cache-max-size", "-1", "cache", "status"],
    );
    assert!(!output.status.success());
}

#[cfg(unix)]
#[test]
fn cache_clean_refuses_a_native_cache_parent_link_to_persistent_models() {
    let temp = tempfile::tempdir().unwrap();
    let model = temp.path().join("data/models/uv/unique-model.gguf");
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, b"unique model data").unwrap();
    let archive = temp.path().join("cache/downloads/archive.tar.gz");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&archive, b"cached download").unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("data/models"),
        temp.path().join("cache/pkg"),
    )
    .unwrap();
    for action in ["clean", "prune"] {
        let output = run_isolated(temp.path(), &["--yes", "cache", action]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("symlink in cache path"));
    }
    assert_eq!(std::fs::read(&model).unwrap(), b"unique model data");
    assert_eq!(std::fs::read(&archive).unwrap(), b"cached download");
}

#[test]
fn cache_clean_preflights_pip_and_uv_lock_before_removing_downloads() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let archive = root.join("cache/downloads/archive.tar.gz");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&archive, b"cached download").unwrap();
    let uv = root.join("cache/pkg/uv");
    std::fs::create_dir_all(&uv).unwrap();
    std::fs::write(uv.join("wheel"), b"cached wheel").unwrap();
    let pip = root.join("cache/pkg/pip");
    std::fs::write(&pip, b"not a directory").unwrap();

    let output = run_isolated(root, &["--yes", "cache", "clean"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr).replace('\\', "/");
    assert!(stderr.contains("/cache/pkg/pip"), "{stderr}");
    assert!(archive.is_file());
    assert!(uv.join("wheel").is_file());

    std::fs::remove_file(&pip).unwrap();
    std::fs::create_dir(uv.join(".lock")).unwrap();
    for action in ["clean", "prune"] {
        let output = run_isolated(root, &["--yes", "cache", action]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("must be a regular file"));
    }
    assert!(archive.is_file());
    assert!(uv.join("wheel").is_file());
}

#[test]
fn configurable_tool_order_and_conflict_evidence_are_shared_by_cli_selection() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path();
    std::fs::write(
        p.join("osdk.toml"),
        "[tools]\nnode='20.0.0'\n[settings.precedence]\ntool_order=['.node-version','.nvmrc']\n",
    )
    .unwrap();
    std::fs::write(p.join(".node-version"), "22.1.0\n").unwrap();
    std::fs::write(p.join(".nvmrc"), "22\n").unwrap();
    let result = run_isolated(p, &["current", "node"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("node 22.1.0"), "{stdout}");
    // The losing declarations are explained as readable lines under the tool,
    // not dumped as a JSON array above it.
    assert!(!stdout.contains("\"status\""), "{stdout}");
    let shadowed: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("  shadowed: "))
        .collect();
    assert_eq!(shadowed.len(), 2, "{stdout}");
    assert!(
        shadowed.iter().any(|line| line.contains("tools.node")),
        "{stdout}"
    );
    std::fs::write(p.join("osdk.toml"),"[tools]\nnode='20.0.0'\n[settings.precedence]\ntool_order=['.node-version']\ntool_conflicts='error'\n").unwrap();
    let result = run_isolated(p, &["current", "node"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("incompatible requirements"));
    // An explicitly versioned operand bypasses project conflict resolution.
    let result = run_isolated(p, &["where", "node@20.0.0"]);
    assert!(!String::from_utf8_lossy(&result.stderr).contains("incompatible requirements"));
}

#[test]
fn explicit_python_deps_does_not_validate_unrelated_native_tool_files() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path();
    std::fs::write(p.join("osdk.toml"), "[deps.uv]\n").unwrap();
    std::fs::write(
        p.join("pyproject.toml"),
        "[project]\nname='fixture'\nversion='1.0.0'\n",
    )
    .unwrap();
    std::fs::write(p.join(".nvmrc"), "invalid multiple versions").unwrap();
    std::fs::write(p.join("rust-toolchain.toml"), "invalid TOML").unwrap();
    std::fs::write(p.join("package.json"), r#"{"packageManager":false}"#).unwrap();
    let output = run_isolated(p, &["deps", "--list", "--explain"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("uv"));
}

#[test]
fn current_reports_ignored_declarations_even_without_a_winner() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(
        t.path().join("package.json"),
        r#"{"packageManager":"yarn@https://user:SECRET@private.invalid/archive"}"#,
    )
    .unwrap();
    let result = run_isolated(t.path(), &["current", "npm"]);
    assert!(result.status.success());
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.contains("npm (no applicable declaration)"),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("  ignored: ") && line.contains("packageManager")),
        "{stdout}"
    );
    assert!(!stdout.contains("SECRET"));
}

#[cfg(unix)]
#[test]
fn explicit_exec_version_bypasses_project_conflicts_during_shim_maintenance() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path();
    write_fake_registry_manager(
        p,
        "npm",
        "10.0.0",
        "npm",
        "#!/bin/sh\nprintf 'explicit-exec-ok\\n'\n",
    );
    std::fs::write(
        p.join("osdk.toml"),
        "[tools]\nnode='22.0.0'\n[settings.precedence]\ntool_conflicts='error'\n",
    )
    .unwrap();
    std::fs::write(p.join(".nvmrc"), "24.0.0").unwrap();
    let output = run_isolated(
        p,
        &[
            "exec",
            "--tool",
            "npm@10.0.0",
            "--tool",
            "node@20.0.0",
            "--",
            "npm",
            "--version",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("explicit-exec-ok"));
    let implicit = run_isolated(p, &["current", "node"]);
    assert!(!implicit.status.success());
    assert!(String::from_utf8_lossy(&implicit.stderr).contains("incompatible requirements"));
}

#[cfg(unix)]
#[test]
fn exec_native_global_keeps_explicit_node_and_system_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for version in ["20.0.0", "22.0.0"] {
        let install = root.join("installs/node").join(version);
        write_executable(
            &install.join("bin/node"),
            &format!("#!/bin/sh\necho NODE_{version}\n"),
        );
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
    }
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode='20.0.0'\n").unwrap();
    write_executable(
        &root.join("data/global/npm/bin/global-probe"),
        "#!/usr/bin/env node\n",
    );
    // No ambient shims or global bin are needed; exec selects the native entry.
    let output = run_isolated_in(
        root,
        root,
        &[
            "--offline",
            "exec",
            "-t",
            "node@22.0.0",
            "--",
            "global-probe",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("NODE_22.0.0"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("NODE_20.0.0"));
    let bin = root.join("external/bin");
    write_executable(
        &bin.join("node"),
        "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo v24.0.0; else echo SYSTEM_NODE; fi\n",
    );
    std::fs::write(
        root.join("osdk.toml"),
        "[settings.precedence]\ntool_order=['system']\n",
    )
    .unwrap();
    let output = run_isolated_in_with_env(
        root,
        root,
        &["--offline", "exec", "-t", "node", "--", "global-probe"],
        &[("PATH", bin.to_str().unwrap())],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("SYSTEM_NODE"));
}

#[cfg(windows)]
#[test]
fn exec_native_global_windows_cmd_keeps_explicit_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("exec global with spaces");
    std::fs::create_dir_all(&root).unwrap();
    for version in ["20.0.0", "22.0.0"] {
        let install = root.join("installs/node").join(version);
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(
            install.join("node.cmd"),
            format!("@echo off\r\necho NODE_{version}\r\n"),
        )
        .unwrap();
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
    }
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode='20.0.0'\n").unwrap();
    let bin = root.join("data/global/npm");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("global-probe.cmd"),
        "@echo off\r\ncall node.cmd\r\n",
    )
    .unwrap();
    let output = run_isolated_in(
        &root,
        &root,
        &[
            "--offline",
            "exec",
            "-t",
            "node@22.0.0",
            "--",
            "global-probe",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("NODE_22.0.0"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("NODE_20.0.0"));
}

#[test]
fn reshim_updates_native_npm_defaults_in_existing_installs() {
    let temp = tempfile::tempdir().unwrap();
    let installs = temp.path().join("installs");
    let mut configs = Vec::new();
    for version in ["20.0.0", "22.0.0"] {
        let root = installs.join("node").join(version);
        let npm = root.join(if cfg!(windows) {
            "node_modules/npm"
        } else {
            "lib/node_modules/npm"
        });
        std::fs::create_dir_all(&npm).unwrap();
        std::fs::write(root.join(".osdk-complete"), "").unwrap();
        configs.push(npm.join("npmrc"));
    }
    let npm = installs.join("npm/11.0.0");
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::write(npm.join(".osdk-complete"), "").unwrap();
    configs.push(npm.join("npmrc"));
    for config in &configs {
        std::fs::write(
            config,
            "prefix=${APPDATA}/npm\nregistry=https://example.test/\n",
        )
        .unwrap();
    }
    for phase in 0..3 {
        let output = if phase == 2 {
            // Selecting a system runtime must not prevent maintenance of
            // managed installations that still exist on disk.
            for config in &configs {
                std::fs::write(
                    config,
                    "prefix=\"old-default\"\nregistry=https://example.test/\n",
                )
                .unwrap();
            }
            std::fs::write(
                temp.path().join("config/config.toml"),
                "[settings.precedence]\ntool_order = [\"system\", \"osdk\"]\n",
            )
            .unwrap();
            let external = temp.path().join("external");
            std::fs::create_dir_all(&external).unwrap();
            for name in ["node", "npm"] {
                let file = external.join(if cfg!(windows) {
                    format!("{name}.exe")
                } else {
                    name.to_string()
                });
                std::fs::write(&file, "#!/bin/sh\nexit 55\n").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            run_isolated_in_with_env(
                temp.path(),
                temp.path(),
                &["reshim"],
                &[("PATH", &external.display().to_string())],
            )
        } else {
            run_isolated(temp.path(), &["reshim"])
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let prefix = temp.path().join("data").join("global").join("npm");
        for config in &configs {
            let text = std::fs::read_to_string(config).unwrap();
            let configured: String = serde_json::from_str(
                text.lines()
                    .find_map(|line| line.strip_prefix("prefix="))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(PathBuf::from(configured), prefix, "{text}");
            assert_eq!(text.matches("prefix=").count(), 1);
            assert!(text.contains("registry=https://example.test/"));
        }
    }
}

fn write_legacy_global_package(
    root: &Path,
    version: &str,
    name: &str,
    package_version: &str,
) -> PathBuf {
    let prefix = root.join("installs/node").join(version);
    std::fs::create_dir_all(&prefix).unwrap();
    std::fs::write(prefix.join(".osdk-complete"), "").unwrap();
    let package = prefix
        .join(if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        })
        .join(name);
    std::fs::create_dir_all(package.join("bin")).unwrap();
    std::fs::write(
        package.join("package.json"),
        serde_json::json!({"name":name,"version":package_version,"bin":{name:"bin/cli.js"}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(package.join("bin/cli.js"), "console.log('fixture')").unwrap();
    package
}

#[test]
fn doctor_reports_legacy_node_global_packages_and_shared_duplicates() {
    let temp = tempfile::tempdir().unwrap();
    let first = write_legacy_global_package(temp.path(), "20.0.0", "agentbuddy", "1.7.11");
    let second = write_legacy_global_package(temp.path(), "22.0.0", "other-cli", "2.0.0");
    let shared = temp.path().join("data/global/npm").join(if cfg!(windows) {
        "node_modules/agentbuddy"
    } else {
        "lib/node_modules/agentbuddy"
    });
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join("package.json"),
        r#"{"name":"agentbuddy","version":"1.5.10"}"#,
    )
    .unwrap();
    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "agentbuddy@1.7.11",
        "agentbuddy@1.5.10",
        "other-cli@2.0.0",
        "--to-global",
        "--keep-shared --package agentbuddy",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(first.exists() && second.exists());
}

#[cfg(unix)]
#[test]
fn doctor_reports_blocked_global_install_scripts_and_missing_bin() {
    let temp = tempfile::tempdir().unwrap();
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 0\n");
    // Make the fake manager look like npm 12 so the diagnosis uses the
    // version's allow-scripts policy instead of an older default.
    let npm_package = temp.path().join("installs/node/20.0.0/node_modules/npm");
    std::fs::create_dir_all(&npm_package).unwrap();
    std::fs::write(
        npm_package.join("package.json"),
        r#"{"name":"npm","version":"12.1.0"}"#,
    )
    .unwrap();
    // The postinstall would have created bin/cli.js; the script was blocked, so
    // the declared bin target is missing.
    write_blocked_global_package(temp.path());

    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "blocked-cli@1.0.0",
        "postinstall",
        "did not allow them",
        "--allow-scripts=blocked-cli",
        "which is missing",
        "bin/cli.js",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    // The package was installed; the diagnosis must not claim the install failed.
    assert!(!text.contains("install failed"), "{text}");

    // Positive control: an effective allow entry removes the policy warning,
    // while the missing artifact stays visible.
    std::fs::write(
        temp.path().join("home/.npmrc"),
        "allow-scripts=blocked-cli\n",
    )
    .unwrap();
    let allowed = run_isolated(temp.path(), &["doctor"]);
    let allowed_text = String::from_utf8_lossy(&allowed.stdout);
    assert!(
        !allowed_text.contains("did not allow them"),
        "{allowed_text}"
    );
    assert!(allowed_text.contains("which is missing"), "{allowed_text}");

    // ignore-scripts wins over the allow list, as npm itself documents.
    std::fs::write(
        temp.path().join("home/.npmrc"),
        "allow-scripts=blocked-cli\nignore-scripts=true\n",
    )
    .unwrap();
    let ignored = run_isolated(temp.path(), &["doctor"]);
    let ignored_text = String::from_utf8_lossy(&ignored.stdout);
    assert!(
        ignored_text.contains("ignore-scripts is enabled"),
        "{ignored_text}"
    );
}

#[cfg(unix)]
#[test]
fn doctor_translates_global_script_states_reasons_and_sources() {
    let temp = tempfile::tempdir().unwrap();
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 0\n");
    let npm_package = temp.path().join("installs/node/20.0.0/node_modules/npm");
    std::fs::create_dir_all(&npm_package).unwrap();
    std::fs::write(
        npm_package.join("package.json"),
        r#"{"name":"npm","version":"12.1.0"}"#,
    )
    .unwrap();
    let package = temp
        .path()
        .join("data/global/npm/lib/node_modules/blocked-cli");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        serde_json::json!({
            "name": "blocked-cli", "version": "1.0.0",
            "bin": { "missing": "missing.js", "shell": "shell.exe" },
            "scripts": { "postinstall": "node install.js" }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(package.join("shell.exe"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::create_dir_all(temp.path().join("home")).unwrap();
    std::fs::write(temp.path().join("home/.npmrc"), "ignore-scripts=true\n").unwrap();
    let output = run_isolated(temp.path(), &["--lang", "zh", "doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "已启用 ignore-scripts",
        "该文件不存在",
        "是以 .exe 命名的 shell 脚本",
        "ignore-scripts 会覆盖所有放行规则",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    for english in [
        "which is",
        "该文件missing",
        "ignore-scripts is enabled",
        "manager default",
        "overrides every allow entry",
    ] {
        assert!(!text.contains(english), "untranslated {english}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn doctor_follows_a_user_npmrc_globalconfig_redirect() {
    let temp = tempfile::tempdir().unwrap();
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 0\n");
    // npm 10 runs install scripts by default, so only an `ignore-scripts` read
    // from the redirected global config can explain a blocked result.
    let npm_package = temp.path().join("installs/node/20.0.0/node_modules/npm");
    std::fs::create_dir_all(&npm_package).unwrap();
    std::fs::write(
        npm_package.join("package.json"),
        r#"{"name":"npm","version":"10.9.9"}"#,
    )
    .unwrap();
    let package = temp
        .path()
        .join("data/global/npm/lib/node_modules/redirected");
    std::fs::create_dir_all(package.join("bin")).unwrap();
    std::fs::write(
        package.join("package.json"),
        serde_json::json!({
            "name": "redirected",
            "version": "1.0.0",
            "bin": { "redirected": "bin/cli.js" },
            "scripts": { "postinstall": "node scripts/postinstall.js" }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(package.join("bin/cli.js"), b"#!/usr/bin/env node\n").unwrap();

    let custom = temp.path().join("custom-npmrc");
    std::fs::write(&custom, "ignore-scripts=true\n").unwrap();
    std::fs::create_dir_all(temp.path().join("home")).unwrap();
    std::fs::write(
        temp.path().join("home/.npmrc"),
        "globalconfig=${CUSTOM_NPMRC}\n",
    )
    .unwrap();

    let custom_value = custom.display().to_string();
    let output = run_isolated_in_with_env(
        temp.path(),
        temp.path(),
        &["doctor"],
        &[("CUSTOM_NPMRC", custom_value.as_str())],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("redirected@1.0.0"), "{text}");
    assert!(text.contains("ignore-scripts is enabled"), "{text}");

    // Negative control: without the variable the placeholder cannot resolve, so
    // the redirect is not silently treated as the default global config.
    let unresolved = run_isolated(temp.path(), &["doctor"]);
    let unresolved_text = String::from_utf8_lossy(&unresolved.stdout);
    assert!(
        !unresolved_text.contains("ignore-scripts is enabled"),
        "{unresolved_text}"
    );
}

#[cfg(unix)]
fn write_fake_standalone_npm(root: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;

    let install = root.join("installs/npm").join(version);
    let bin = install.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(install.join(".osdk-complete"), b"").unwrap();
    std::fs::write(
        install.join("package.json"),
        format!(r#"{{"name":"npm","version":"{version}"}}"#),
    )
    .unwrap();
    let npm = bin.join("npm");
    std::fs::write(&npm, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(npm, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn write_blocked_global_package(root: &Path) {
    let package = root.join("data/global/npm/lib/node_modules/blocked-cli");
    std::fs::create_dir_all(package.join("bin")).unwrap();
    std::fs::write(
        package.join("package.json"),
        serde_json::json!({
            "name": "blocked-cli",
            "version": "1.0.0",
            "bin": { "blocked-cli": "bin/cli.js" },
            "scripts": { "postinstall": "node scripts/postinstall.js" }
        })
        .to_string(),
    )
    .unwrap();
    // npm 12 qualifies the allow-scripts entry by resolved source.
    std::fs::write(
        package.parent().unwrap().join(".package-lock.json"),
        serde_json::json!({
            "lockfileVersion": 3,
            "packages": { "node_modules/blocked-cli": {
                "version": "1.0.0",
                "resolved": "https://registry.example.test/blocked-cli/-/blocked-cli-1.0.0.tgz"
            }}
        })
        .to_string(),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn doctor_uses_the_selected_node_npm_instead_of_an_unselected_standalone_npm() {
    let temp = tempfile::tempdir().unwrap();
    // The selected Node bundles npm 10, which runs install scripts by default.
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 0\n");
    let npm_package = temp.path().join("installs/node/20.0.0/node_modules/npm");
    std::fs::create_dir_all(&npm_package).unwrap();
    std::fs::write(
        npm_package.join("package.json"),
        r#"{"name":"npm","version":"10.9.9"}"#,
    )
    .unwrap();
    // A newer standalone npm is installed but never selected. The shim would
    // still run the Node-bundled copy, so doctor must not report npm 12's
    // allow-scripts policy as if it were the current one.
    write_fake_standalone_npm(temp.path(), "12.1.0");
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();
    write_blocked_global_package(temp.path());

    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("blocked-cli@1.0.0"), "{text}");
    // npm 10 allows scripts, so no policy warning may come from npm 12.
    assert!(!text.contains("did not allow them"), "{text}");
    assert!(!text.contains("--allow-scripts=blocked-cli"), "{text}");
    // The missing artifact is still reported on its own.
    assert!(text.contains("which is missing"), "{text}");
}

#[cfg(unix)]
#[test]
fn doctor_uses_an_explicitly_selected_standalone_npm_over_the_node_copy() {
    let temp = tempfile::tempdir().unwrap();
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 0\n");
    let npm_package = temp.path().join("installs/node/20.0.0/node_modules/npm");
    std::fs::create_dir_all(&npm_package).unwrap();
    std::fs::write(
        npm_package.join("package.json"),
        r#"{"name":"npm","version":"10.9.9"}"#,
    )
    .unwrap();
    write_fake_standalone_npm(temp.path(), "12.1.0");
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\nnode = \"20.0.0\"\nnpm = \"12.1.0\"\n",
    )
    .unwrap();
    write_blocked_global_package(temp.path());

    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    // The shim runs the selected npm 12, so doctor must report its policy.
    assert!(text.contains("blocked-cli@1.0.0"), "{text}");
    assert!(text.contains("did not allow them"), "{text}");
    assert!(text.contains("--allow-scripts=blocked-cli"), "{text}");
}

#[cfg(unix)]
#[test]
fn doctor_uses_a_selected_node_bundled_npm_12_over_an_older_standalone_npm() {
    let temp = tempfile::tempdir().unwrap();
    // Mirror of the previous case: the selected Node bundles npm 12, while an
    // older standalone npm is installed but never selected. Doctor must follow
    // the Node copy the shim would run and report npm 12's blocked policy.
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 0\n");
    let npm_package = temp.path().join("installs/node/20.0.0/node_modules/npm");
    std::fs::create_dir_all(&npm_package).unwrap();
    std::fs::write(
        npm_package.join("package.json"),
        r#"{"name":"npm","version":"12.1.0"}"#,
    )
    .unwrap();
    write_fake_standalone_npm(temp.path(), "10.9.9");
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();
    write_blocked_global_package(temp.path());

    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("blocked-cli@1.0.0"), "{text}");
    assert!(text.contains("did not allow them"), "{text}");
    assert!(text.contains("--allow-scripts=blocked-cli"), "{text}");
    assert!(!text.contains("installed but not selected"), "{text}");
}

#[cfg(unix)]
#[test]
fn doctor_labels_an_unselected_installed_manager_as_a_candidate() {
    let temp = tempfile::tempdir().unwrap();
    // The shim may find host npm on the original PATH. Doctor must label
    // this unselected managed policy without predicting the host result.
    write_fake_standalone_npm(temp.path(), "12.1.0");
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(temp.path().join("config/config.toml"), "[tools]\n").unwrap();
    write_blocked_global_package(temp.path());

    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("installed but not selected"), "{text}");
    assert!(text.contains("candidate policy only"), "{text}");
    assert!(!text.contains("the shim would report"), "{text}");
    assert!(text.contains("blocked-cli@1.0.0"), "{text}");
}

#[cfg(unix)]
#[test]
fn doctor_system_npm_checks_its_native_prefix_instead_of_the_managed_prefix() {
    use std::os::unix::fs::PermissionsExt;
    for user_config in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let native = root.join("native");
        std::fs::create_dir_all(native.join("bin")).unwrap();
        let marker = root.join("executed-manager-or-node");
        for (name, version) in [("npm", "12.1.0"), ("node", "v24.0.0")] {
            let executable = native.join("bin").join(name);
            std::fs::write(
                &executable,
                format!(
                    "#!/bin/sh\nprintf '%s' '{name}' >> '{}'\nprintf '{version}\\n'\n",
                    marker.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let metadata = native.join("lib/node_modules/npm");
        std::fs::create_dir_all(&metadata).unwrap();
        std::fs::write(
            metadata.join("package.json"),
            r#"{"name":"npm","version":"12.1.0"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/config.toml"),
            "[settings.precedence]\ntool_order=['system','osdk']\n",
        )
        .unwrap();
        write_blocked_global_package(root);
        let prefix = root.join("different native prefix");
        let package = prefix.join("lib/node_modules/native-only");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("package.json"), r#"{"name":"native-only","version":"1.0.0","scripts":{"postinstall":"exit 0"},"bin":{"native-only":"bin/cli.js"}}"#).unwrap();
        std::fs::write(package.join("bin/cli.js"), "console.log('READY')").unwrap();
        std::fs::write(prefix.join("lib/node_modules/.package-lock.json"), r#"{"packages":{"node_modules/native-only":{"name":"native-only","version":"1.0.0","resolved":"https://registry.npmjs.org/native-only/-/native-only-1.0.0.tgz"}}}"#).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".npmrc"),
            if user_config {
                format!("prefix={}\n", prefix.display())
            } else {
                String::new()
            },
        )
        .unwrap();
        let path = format!("{}:/usr/bin:/bin", native.join("bin").display());
        let prefix_text = prefix.display().to_string();
        let mut env = vec![("PATH", path.as_str())];
        if !user_config {
            env.push(("npm_config_prefix", prefix_text.as_str()));
        }
        let output = run_isolated_in_with_env(root, root, &["doctor"], &env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!marker.exists(), "doctor executed a host tool");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("native-only@1.0.0"), "{text}");
        assert!(text.contains("did not allow them"), "{text}");
        assert!(!text.contains("blocked-cli@1.0.0"), "{text}");
    }
}

#[cfg(unix)]
#[test]
fn shared_node_migration_plans_duplicates_without_changing_packages() {
    let temp = tempfile::tempdir().unwrap();
    let source = write_legacy_global_package(temp.path(), "20.0.0", "agentbuddy", "1.7.11");
    write_fake_managed_npm(temp.path(), "20.0.0", "#!/bin/sh\nexit 99\n");
    let shared = temp
        .path()
        .join("data/global/npm/lib/node_modules/agentbuddy");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join("package.json"),
        r#"{"name":"agentbuddy","version":"1.5.10"}"#,
    )
    .unwrap();
    let output = run_isolated(
        temp.path(),
        &[
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to-global",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("1.7.11") && text.contains("1.5.10") && text.contains("--package agentbuddy"),
        "{text}"
    );
    assert!(
        text.contains("\n    select Node: --package agentbuddy\n"),
        "{text}"
    );
    assert!(
        text.contains("keep shared: --keep-shared --package agentbuddy"),
        "{text}"
    );
    assert!(!text.contains(&*source.to_string_lossy()), "{text}");
    let apply = run_isolated(
        temp.path(),
        &[
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to-global",
            "--apply",
        ],
    );
    assert!(!apply.status.success());
    assert!(
        String::from_utf8_lossy(&apply.stderr).contains("version conflicts; no packages changed")
    );
    assert!(source.exists());
    assert!(std::fs::read_to_string(shared.join("package.json"))
        .unwrap()
        .contains("1.5.10"));
}

fn add_npm_install_script(package: &Path) {
    let manifest = package.join("package.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    value["scripts"] = serde_json::json!({"postinstall":"node postinstall.js"});
    std::fs::write(manifest, value.to_string()).unwrap();
}

#[test]
fn shared_node_migration_script_opt_in_is_previewed_without_running_npm() {
    let temp = tempfile::tempdir().unwrap();
    let source = write_legacy_global_package(temp.path(), "20.0.0", "agentbuddy", "1.7.11");
    add_npm_install_script(&source);
    let prefix = temp.path().join("installs/node/20.0.0");
    let npm = if cfg!(windows) {
        prefix.join("npm.cmd")
    } else {
        prefix.join("bin/npm")
    };
    std::fs::create_dir_all(npm.parent().unwrap()).unwrap();
    std::fs::write(npm, "exit 99").unwrap();
    let args = [
        "node",
        "migrate-packages",
        "--from",
        "20.0.0",
        "--to-global",
        "--package",
        "agentbuddy",
    ];
    let skipped = run_isolated(temp.path(), &args);
    assert!(
        skipped.status.success(),
        "{}",
        String::from_utf8_lossy(&skipped.stderr)
    );
    let text = String::from_utf8_lossy(&skipped.stdout);
    assert!(
        text.contains("--allow-scripts") && text.contains("source kept"),
        "{text}"
    );
    assert!(!text.contains("--apply"), "{text}");
    let shared = temp.path().join("data/global/npm").join(if cfg!(windows) {
        "node_modules/agentbuddy"
    } else {
        "lib/node_modules/agentbuddy"
    });
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join("package.json"),
        r#"{"name":"agentbuddy","version":"1.5.10"}"#,
    )
    .unwrap();
    for language in ["en", "zh"] {
        let allowed = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &[&args[..], &["--allow-scripts"]].concat(),
            &[("OSDK_LANG", language)],
        );
        assert!(
            allowed.status.success(),
            "{}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        let text = String::from_utf8_lossy(&allowed.stdout);
        let (heading, replacement, scripts, target) = if language == "en" {
            (
                "Preview: Node 20.0.0 -> shared npm",
                "  agentbuddy@1.7.11 (replaces shared 1.5.10)",
                "Scripts: enabled (including dependencies)",
                "Target:",
            )
        } else {
            (
                "预览：Node 20.0.0 → 共享 npm",
                "  agentbuddy@1.7.11（替换共享版本 1.5.10）",
                "安装脚本：启用（含依赖）",
                "目标目录：",
            )
        };
        assert!(text.starts_with(heading), "{text}");
        assert!(text.contains(&format!("\n{replacement}\n")), "{text}");
        assert!(text.contains(scripts), "{text}");
        let lines = text.lines().collect::<Vec<_>>();
        let target_index = lines.iter().position(|line| *line == target).unwrap();
        let rendered_path = lines[target_index + 1].strip_prefix("  ").unwrap();
        assert_eq!(
            Path::new(rendered_path),
            temp.path().join("data/global/npm"),
            "{text}"
        );
        assert!(
            !text.contains("--package") && !text.contains("--allow-scripts"),
            "{text}"
        );
        assert_eq!(text.matches(rendered_path).count(), 1, "{text}");
    }
    assert!(source.exists());
    assert!(std::fs::read_to_string(shared.join("package.json"))
        .unwrap()
        .contains("1.5.10"));
}

#[test]
fn shared_node_migration_script_opt_in_requires_named_shared_packages() {
    let temp = tempfile::tempdir().unwrap();
    for target in [["--to-global", ""], ["--to", "22.0.0"]] {
        let mut args = vec![
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--allow-scripts",
            target[0],
        ];
        if !target[1].is_empty() {
            args.push(target[1]);
        }
        let output = run_isolated(temp.path(), &args);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("--package") && error.contains("required"),
            "{error}"
        );
    }
}

#[cfg(unix)]
fn shared_migration_fixture(root: &Path, install_result: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let source = write_legacy_global_package(root, "20.0.0", "agentbuddy", "1.7.11");
    let shared = root.join("data/global/npm/lib/node_modules/agentbuddy");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join("package.json"),
        r#"{"name":"agentbuddy","version":"1.5.10"}"#,
    )
    .unwrap();
    std::fs::write(shared.join("original"), "preserve old copy on failure").unwrap();
    let source_config = root.join("installs/node/20.0.0/lib/node_modules/npm");
    std::fs::create_dir_all(&source_config).unwrap();
    let script = format!(
        r#"#!/bin/sh
command="$1"
while [ "$#" -gt 0 ]; do
  if [ "$1" = --prefix ]; then prefix="$2"; break; fi
  shift
done
if [ "$command" = install ]; then
  mkdir -p "$prefix/lib/node_modules" "$prefix/bin"
  rm -rf "$prefix/lib/node_modules/agentbuddy"
  cp -R '{}' "$prefix/lib/node_modules/agentbuddy"
  chmod +x "$prefix/lib/node_modules/agentbuddy/bin/cli.js"
  ln -sf ../lib/node_modules/agentbuddy/bin/cli.js "$prefix/bin/agentbuddy"
  {install_result}
elif [ "$command" = uninstall ]; then
  rm -rf "$prefix/lib/node_modules/agentbuddy"
fi
"#,
        source.display()
    );
    write_fake_managed_npm(root, "20.0.0", &script);
    std::fs::set_permissions(
        source.join("bin/cli.js"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    (source, shared)
}

fn keep_shared_launchers(prefix: &Path, name: &str, target: &str) -> Vec<PathBuf> {
    #[cfg(unix)]
    {
        let launcher = prefix.join("bin").join(name);
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(Path::new("..").join(target), &launcher).unwrap();
        vec![launcher]
    }
    #[cfg(windows)]
    {
        let cmd = prefix.join(format!("{name}.cmd"));
        let sh = prefix.join(name);
        let ps1 = prefix.join(format!("{name}.ps1"));
        let windows_target = target.replace('/', "\\");
        std::fs::write(
            &cmd,
            format!(
                "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\nnode \"%dp0%\\{windows_target}\" %*\r\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &sh,
            format!("#!/bin/sh\nexec node \"$basedir/{target}\" \"$@\"\n"),
        )
        .unwrap();
        std::fs::write(
            &ps1,
            format!("#!/usr/bin/env pwsh\n& \"node$exe\" \"$basedir/{target}\" $args\n"),
        )
        .unwrap();
        vec![cmd, sh, ps1]
    }
}

fn keep_shared_launcher_contents(launchers: &[PathBuf]) -> Vec<Vec<u8>> {
    launchers
        .iter()
        .map(|launcher| {
            if launcher.is_symlink() {
                std::fs::read_link(launcher)
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec()
            } else {
                std::fs::read(launcher).unwrap()
            }
        })
        .collect()
}

#[test]
fn shared_node_migration_keep_shared_only_cleans_owned_legacy_entries() {
    use osdk_core::store::dirlink;

    let modules = if cfg!(windows) {
        "node_modules"
    } else {
        "lib/node_modules"
    };
    for problem in [
        "",
        "missing shared",
        "same version",
        "unowned shared",
        "unowned legacy",
        "missing package",
        "linked package",
        "unselected alias",
        "unrelated shim",
    ] {
        let temp = tempfile::Builder::new()
            .prefix("Node 迁移 ")
            .tempdir()
            .unwrap();
        let root = temp.path();
        let old = write_legacy_global_package(root, "20.0.0", "agentbuddy", "1.7.11");
        add_npm_install_script(&old);
        let other_version = write_legacy_global_package(root, "22.0.0", "agentbuddy", "1.7.11");
        let other_package = write_legacy_global_package(root, "20.0.0", "other-cli", "2.0.0");
        let old_prefix = root.join("installs/node/20.0.0");
        let npm = if cfg!(windows) {
            old_prefix.join("npm.cmd")
        } else {
            old_prefix.join("bin/npm")
        };
        std::fs::create_dir_all(npm.parent().unwrap()).unwrap();
        std::fs::write(npm, "exit 99").unwrap();

        let target = format!("{modules}/agentbuddy/bin/cli.js");
        let other_target = format!("{modules}/other-cli/bin/cli.js");
        let old_bins = keep_shared_launchers(
            &old_prefix,
            "agentbuddy",
            if problem == "unowned legacy" {
                &other_target
            } else {
                &target
            },
        );
        let other_bins = keep_shared_launchers(&old_prefix, "other-cli", &other_target);

        let shared_prefix = root.join("data/global/npm");
        let shared_modules = shared_prefix.join(modules);
        let shared = shared_modules.join("agentbuddy");
        let cli = shared.join("bin/cli.js");
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        let manifest = serde_json::json!({
            "name": "agentbuddy",
            "version": if problem == "same version" { "1.7.11" } else { "2.14.0" },
            "bin": {"agentbuddy": "bin/cli.js"},
            "scripts": {"postinstall": "exit 99"},
        })
        .to_string();
        std::fs::write(shared.join("package.json"), &manifest).unwrap();
        std::fs::write(&cli, "shared fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let external = root.join("local project");
        std::fs::create_dir_all(external.join("bin")).unwrap();
        std::fs::write(
            external.join("package.json"),
            r#"{"name":"local-cli","version":"1.0.0"}"#,
        )
        .unwrap();
        let external_target = external.join("bin/cli.js");
        std::fs::write(&external_target, "original local project").unwrap();
        let external_link = shared_modules.join("linked");
        dirlink::create(&external, &external_link).unwrap();
        if problem == "linked package" {
            dirlink::create(&external, &old_prefix.join(modules).join("linked")).unwrap();
        }
        if problem == "unselected alias" {
            dirlink::create(&old, &old_prefix.join(modules).join("another-name")).unwrap();
        }
        let shared_bins = match problem {
            "missing shared" => Vec::new(),
            "unowned shared" => keep_shared_launchers(
                &shared_prefix,
                "agentbuddy",
                &format!("{modules}/linked/bin/cli.js"),
            ),
            _ => keep_shared_launchers(&shared_prefix, "agentbuddy", &target),
        };

        let shim = root
            .join("data/bin")
            .join(format!("osdk-shim{}", std::env::consts::EXE_SUFFIX));
        std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
        std::fs::write(shim, "fixture shim").unwrap();
        let command_shim = root.join("data/shims/agentbuddy");
        if problem == "unrelated shim" {
            std::fs::create_dir_all(command_shim.parent().unwrap()).unwrap();
            std::fs::write(&command_shim, "unrelated").unwrap();
        }
        let name = match problem {
            "linked package" => "linked",
            "missing package" => "missing",
            _ => "agentbuddy",
        };
        let args = [
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to-global",
            "--keep-shared",
            "--package",
            name,
        ];

        let old_contents = keep_shared_launcher_contents(&old_bins);
        let shared_contents = keep_shared_launcher_contents(&shared_bins);
        let other_contents = keep_shared_launcher_contents(&other_bins);
        let preview = run_isolated(root, &args);
        let good = matches!(problem, "" | "same version");
        assert_eq!(
            preview.status.success(),
            good || problem == "unrelated shim",
            "{problem}: {preview:?}"
        );
        assert!(old.exists(), "{problem}");
        assert_eq!(keep_shared_launcher_contents(&old_bins), old_contents);
        assert_eq!(keep_shared_launcher_contents(&shared_bins), shared_contents);
        if good {
            assert!(String::from_utf8_lossy(&preview.stdout).contains("keep agentbuddy@"));
        }

        let output = run_isolated(root, &[args.as_slice(), &["--apply"]].concat());
        assert_eq!(output.status.success(), good, "{problem}: {output:?}");
        assert_eq!(old.exists(), !good, "{problem}");
        if good {
            assert!(old_bins.iter().all(|bin| bin.symlink_metadata().is_err()));
            assert!(command_shim.is_file());
            #[cfg(windows)]
            assert!(command_shim.with_extension("cmd").is_file());
        } else {
            assert_eq!(keep_shared_launcher_contents(&old_bins), old_contents);
        }
        assert_eq!(
            std::fs::read_to_string(shared.join("package.json")).unwrap(),
            manifest
        );
        assert_eq!(std::fs::read_to_string(cli).unwrap(), "shared fixture");
        assert_eq!(keep_shared_launcher_contents(&shared_bins), shared_contents);
        assert_eq!(keep_shared_launcher_contents(&other_bins), other_contents);
        assert!(other_version.exists() && other_package.exists());
        assert!(dirlink::exists(&external_link));
        assert_eq!(
            std::fs::read_to_string(external_target).unwrap(),
            "original local project"
        );
        if problem == "unrelated shim" {
            assert_eq!(std::fs::read_to_string(&command_shim).unwrap(), "unrelated");
        }
    }
}

#[test]
fn shared_node_migration_keep_shared_requires_names_and_excludes_scripts() {
    let temp = tempfile::tempdir().unwrap();
    let base = [
        "node",
        "migrate-packages",
        "--from",
        "24.18.1",
        "--keep-shared",
    ];
    for (args, expected) in [
        (vec!["--to-global"], "--package"),
        (vec!["--to", "22.0.0"], "--to-global"),
        (
            vec!["--to-global", "--package", "example", "--allow-scripts"],
            "--allow-scripts",
        ),
    ] {
        let result = run_isolated(temp.path(), &[base.as_slice(), &args].concat());
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{result:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn shared_node_migration_replaces_selected_duplicate_and_cleans_source_after_verification() {
    for language in ["en", "zh"] {
        let temp = tempfile::tempdir().unwrap();
        let (source, shared) = shared_migration_fixture(temp.path(), "exit 0");
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &[
                "node",
                "migrate-packages",
                "--from",
                "20.0.0",
                "--to-global",
                "--package",
                "agentbuddy",
                "--apply",
            ],
            &[
                ("PATH", "/usr/bin:/bin"),
                ("npm_config_prefix", "/must/not/be/used"),
                ("OSDK_LANG", language),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.starts_with(if language == "en" {
                "Migrating: Node 20.0.0 -> shared npm\n"
            } else {
                "迁移：Node 20.0.0 → 共享 npm\n"
            }),
            "{text}"
        );
        for obsolete in ["--package", "would install", "--apply", "dry-run"] {
            assert!(!text.contains(obsolete), "{obsolete} in {text}");
        }
        assert!(
            text.contains(if language == "en" {
                "migrated 1 package(s); legacy copies removed"
            } else {
                "已迁移 1 个包，旧副本已清理"
            }),
            "{text}"
        );
        assert!(!source.exists());
        assert!(std::fs::read_to_string(shared.join("package.json"))
            .unwrap()
            .contains("1.7.11"));
        assert!(shared.join("bin/cli.js").is_file());
        assert!(temp.path().join("data/global/npm/bin/agentbuddy").is_file());
    }
}

#[cfg(unix)]
#[test]
fn shared_node_migration_runs_opted_in_installs_and_keeps_cleanup_scripts_disabled() {
    for result in [
        "exit 0",
        "exit 9",
        "rm \"$prefix/lib/node_modules/agentbuddy/bin/cli.js\"; exit 0",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (source, shared) = shared_migration_fixture(temp.path(), result);
        add_npm_install_script(&source);
        let other = write_legacy_global_package(temp.path(), "20.0.0", "other-native", "2.0.0");
        add_npm_install_script(&other);
        let project = linked_shared_npm_project(temp.path(), "omem");
        let npm = temp.path().join("installs/node/20.0.0/bin/npm");
        let script = std::fs::read_to_string(&npm).unwrap().replacen(
            "command=\"$1\"",
            r#"if [ "$1" = install ]; then
  case " $* " in *" --ignore-scripts=false "*) ;; *) exit 81 ;; esac
else
  case " $* " in *" --ignore-scripts "*) ;; *) exit 82 ;; esac
fi
command="$1""#,
            1,
        );
        std::fs::write(npm, script).unwrap();
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &[
                "node",
                "migrate-packages",
                "--from",
                "20.0.0",
                "--to-global",
                "--package",
                "agentbuddy",
                "--allow-scripts",
                "--apply",
            ],
            &[
                ("PATH", "/usr/bin:/bin"),
                ("npm_config_ignore_scripts", "true"),
            ],
        );
        assert_eq!(
            output.status.success(),
            result == "exit 0",
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("Scripts: enabled (including dependencies)"),
            "{text}"
        );
        for obsolete in ["--package", "would install", "--apply", "dry-run"] {
            assert!(!text.contains(obsolete), "{obsolete} in {text}");
        }
        assert_eq!(source.exists(), result != "exit 0");
        assert!(other.exists());
        assert!(std::fs::read_to_string(shared.join("package.json"))
            .unwrap()
            .contains(if result == "exit 0" {
                "1.7.11"
            } else {
                "1.5.10"
            }));
        assert_eq!(
            std::fs::read_to_string(project.join("dist/cli.js")).unwrap(),
            "original local project"
        );
    }
}

#[cfg(unix)]
fn linked_shared_npm_project(root: &Path, command: &str) -> PathBuf {
    let project = root.join("omem-project");
    std::fs::create_dir_all(project.join("dist")).unwrap();
    std::fs::write(
        project.join("package.json"),
        serde_json::json!({"name":"@omem-ai/app","version":"0.0.1","bin":{command:"dist/cli.js"}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(project.join("dist/cli.js"), "original local project").unwrap();
    let shared = root.join("data/global/npm");
    std::fs::create_dir_all(shared.join("lib/node_modules")).unwrap();
    std::fs::create_dir_all(shared.join("bin")).unwrap();
    std::os::unix::fs::symlink(&project, shared.join("lib/node_modules/omem-assistant")).unwrap();
    std::os::unix::fs::symlink(
        "../lib/node_modules/omem-assistant/dist/cli.js",
        shared.join("bin").join(command),
    )
    .unwrap();
    project
}

#[cfg(unix)]
#[test]
fn shared_node_migration_preserves_unselected_local_links_without_exposing_them_to_npm() {
    for result in ["exit 0", "exit 9"] {
        let temp = tempfile::tempdir().unwrap();
        let install_result = format!(
            "test ! -e \"$prefix/lib/node_modules/omem-assistant\" || exit 90\n  test ! -L \"$prefix/bin/omem\" || exit 91\n  {result}"
        );
        let (source, shared) = shared_migration_fixture(temp.path(), &install_result);
        let project = linked_shared_npm_project(temp.path(), "omem");
        let prefix = temp.path().join("data/global/npm");
        let args = [
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to-global",
            "--package",
            "agentbuddy",
        ];
        let preview = run_isolated(temp.path(), &args);
        assert!(
            preview.status.success(),
            "{}",
            String::from_utf8_lossy(&preview.stderr)
        );
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &[&args[..], &["--apply"]].concat(),
            &[("PATH", "/usr/bin:/bin")],
        );
        assert_eq!(
            output.status.success(),
            result == "exit 0",
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(source.exists(), result != "exit 0");
        assert!(std::fs::read_to_string(shared.join("package.json"))
            .unwrap()
            .contains(if result == "exit 0" {
                "1.7.11"
            } else {
                "1.5.10"
            }));
        assert_eq!(
            std::fs::read_link(prefix.join("lib/node_modules/omem-assistant")).unwrap(),
            project
        );
        assert_eq!(
            std::fs::read_link(prefix.join("bin/omem")).unwrap(),
            PathBuf::from("../lib/node_modules/omem-assistant/dist/cli.js")
        );
        assert_eq!(
            std::fs::read_to_string(prefix.join("bin/omem")).unwrap(),
            "original local project"
        );
    }
}

#[cfg(unix)]
#[test]
fn shared_node_migration_still_detects_commands_owned_by_local_links() {
    let temp = tempfile::tempdir().unwrap();
    let (source, _) = shared_migration_fixture(temp.path(), "exit 99");
    let project = linked_shared_npm_project(temp.path(), "agentbuddy");
    let output = run_isolated(
        temp.path(),
        &[
            "node",
            "migrate-packages",
            "--from",
            "20.0.0",
            "--to-global",
            "--package",
            "agentbuddy",
            "--apply",
        ],
    );
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("npm command `agentbuddy`") && error.contains("omem-assistant"),
        "{error}"
    );
    assert!(source.exists());
    assert_eq!(
        std::fs::read_to_string(project.join("dist/cli.js")).unwrap(),
        "original local project"
    );
}

#[cfg(unix)]
#[test]
fn shared_node_migration_failure_and_false_success_preserve_both_live_copies() {
    for result in [
        "exit 9",
        "printf '{}' > \"$prefix/lib/node_modules/agentbuddy/package.json\"; exit 0",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (source, shared) = shared_migration_fixture(temp.path(), result);
        let output = run_isolated_in_with_env(
            temp.path(),
            temp.path(),
            &[
                "node",
                "migrate-packages",
                "--from",
                "20.0.0",
                "--to-global",
                "--package",
                "agentbuddy",
                "--apply",
            ],
            &[("PATH", "/usr/bin:/bin")],
        );
        assert!(!output.status.success(), "accepted {result}");
        assert!(source.exists());
        assert!(std::fs::read_to_string(shared.join("package.json"))
            .unwrap()
            .contains("1.5.10"));
        assert_eq!(
            std::fs::read_to_string(shared.join("original")).unwrap(),
            "preserve old copy on failure"
        );
    }
}

#[test]
fn reshim_does_not_assign_legacy_npm_globals_to_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installs/node/20.0.0");
    let bin = if cfg!(windows) {
        root.clone()
    } else {
        root.join("bin")
    };
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(root.join(".osdk-complete"), "").unwrap();
    let shared = temp.path().join("data/global/npm");
    let shared_bin = if cfg!(windows) {
        shared.clone()
    } else {
        shared.join("bin")
    };
    std::fs::create_dir_all(&shared_bin).unwrap();
    for name in ["node", "agentbuddy", "other-cli"] {
        let name = if cfg!(windows) {
            format!("{name}.cmd")
        } else {
            name.to_string()
        };
        let path = bin.join(&name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if name != "node" && name != "node.cmd" {
            std::fs::copy(&path, shared_bin.join(&name)).unwrap();
        }
    }
    let data_bin = temp.path().join("data/bin");
    std::fs::create_dir_all(&data_bin).unwrap();
    std::fs::write(
        data_bin.join(if cfg!(windows) {
            "osdk-shim.exe"
        } else {
            "osdk-shim"
        }),
        "fixture launcher",
    )
    .unwrap();
    let output = run_isolated(temp.path(), &["reshim"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for name in ["node", "agentbuddy", "other-cli"] {
        assert!(temp
            .path()
            .join("data/shims")
            .join(if cfg!(windows) {
                format!("{name}.cmd")
            } else {
                name.to_string()
            })
            .is_file());
    }
}

#[test]
fn reshim_reports_all_conflict_paths_and_still_rebuilds_unrelated_commands() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bun_bin = root.join("installs/bun/1.0.0/bin");
    let npm_bin = root.join(if cfg!(windows) {
        "data/global/npm"
    } else {
        "data/global/npm/bin"
    });
    let pnpm_bin = root.join("data/global/pnpm/bin");
    let data_bin = root.join("data/bin");
    std::fs::create_dir_all(&data_bin).unwrap();
    std::fs::write(
        data_bin.join(if cfg!(windows) {
            "osdk-shim.exe"
        } else {
            "osdk-shim"
        }),
        "fixture launcher",
    )
    .unwrap();
    for (bin, names) in [
        (&bun_bin, vec!["bun"]),
        (
            &npm_bin,
            vec!["bun", "shared-one", "shared-two", "good-cli"],
        ),
        (&pnpm_bin, vec!["shared-one", "shared-two"]),
    ] {
        std::fs::create_dir_all(bin).unwrap();
        for name in names {
            let file = bin.join(if cfg!(windows) {
                format!("{name}.cmd")
            } else {
                name.to_string()
            });
            std::fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }
    std::fs::write(bun_bin.parent().unwrap().join(".osdk-complete"), "").unwrap();
    let output = run_isolated(root, &["reshim"]);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    for name in ["bun", "shared-one", "shared-two"] {
        assert!(error.contains(name), "{error}");
    }
    for bin in [&bun_bin, &npm_bin, &pnpm_bin] {
        assert!(
            error
                .replace('\\', "/")
                .contains(&bin.display().to_string().replace('\\', "/")),
            "{error}"
        );
    }
    assert!(error.contains("bun@1.0.0"), "{error}");
    for name in ["bunx", "good-cli"] {
        assert!(
            root.join("data/shims")
                .join(if cfg!(windows) {
                    format!("{name}.cmd")
                } else {
                    name.to_string()
                })
                .is_file(),
            "lost {name}"
        );
    }
    for name in ["bun", "shared-one", "shared-two"] {
        assert!(
            !root
                .join("data/shims")
                .join(if cfg!(windows) {
                    format!("{name}.cmd")
                } else {
                    name.to_string()
                })
                .exists(),
            "published conflict {name}"
        );
    }
}

#[cfg(unix)]
#[test]
fn doctor_does_not_replace_a_missing_selected_npm_with_an_installed_version() {
    let temp = tempfile::tempdir().unwrap();
    write_fake_standalone_npm(temp.path(), "12.1.0");
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/config.toml"),
        "[tools]\nnpm='8.19.4'\n",
    )
    .unwrap();
    write_blocked_global_package(temp.path());
    let output = run_isolated(temp.path(), &["doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("did not allow them"), "{text}");
    assert!(!text.contains("--allow-scripts=blocked-cli"), "{text}");
}
