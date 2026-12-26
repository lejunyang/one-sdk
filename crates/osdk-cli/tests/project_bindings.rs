use std::process::Command;

fn isolated(temp: &std::path::Path) -> Command {
    // HOME must point into the temp root too, otherwise the child still sees
    // the developer's real shell state (native tool config, ~/.cargo, ...).
    let home = temp.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_osdk"));
    cmd.env("HOME", &home)
        .env("OSDK_CONFIG_DIR", temp.join("config"))
        .env("OSDK_DATA_DIR", temp.join("data"))
        .env("OSDK_CACHE_DIR", temp.join("cache"))
        .env("OSDK_STORE_DIR", temp.join("store"))
        .env("OSDK_INSTALL_DIR", temp.join("installs"));
    cmd
}

#[test]
#[cfg(unix)]
fn isolated_helper_redirects_home_into_the_temp_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let probe = isolated(root)
        .args(["exec", "--no-deps", "--", "sh", "-c", "printf %s \"$HOME\""])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(probe.status.success(), "{probe:?}");
    assert_eq!(
        String::from_utf8_lossy(&probe.stdout).trim_end(),
        root.join("home").to_str().unwrap()
    );
}

fn only_bundle_dir(root: &std::path::Path) -> std::path::PathBuf {
    std::fs::read_dir(root.join("config").join("projects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .expect("exactly one bundle directory")
}

#[test]
fn add_show_list_remove_roundtrip_with_spaces_and_unicode() {
    let temp = tempfile::tempdir().unwrap();
    binding_roundtrip(temp.path());
}

#[test]
#[cfg(unix)]
fn binding_roundtrip_through_a_symlink_uses_the_real_root() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    let alias = temp.path().join("alias");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    binding_roundtrip(&alias);
}

fn binding_roundtrip(root: &std::path::Path) {
    // Space + non-ASCII in the project path.
    let project = root.join("my 项目 svc");
    std::fs::create_dir_all(&project).unwrap();
    // The API returns the real root, including macOS /var symlinks and
    // Windows 8.3 aliases. Keep exact equality against that identity.
    let canonical_project = dunce::canonicalize(&project).unwrap();

    let add = isolated(root)
        .arg("project")
        .arg("add")
        .arg(project.as_path())
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");

    let show = isolated(root)
        .arg("project")
        .arg("show")
        .arg(project.as_path())
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let json: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(json["source"], "external");
    assert_eq!(json["root"], canonical_project.to_str().unwrap());
    assert_eq!(json["missing"], false);
    assert_eq!(json["shadowed_local_config"], serde_json::Value::Null);

    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert!(list.status.success(), "{list:?}");
    assert_eq!(items[0]["root"], canonical_project.to_str().unwrap());

    // The bundle owns its own osdk.lock; nothing landed in the project tree.
    assert!(!project.join("osdk.toml").exists());
    assert!(!project.join("osdk.lock").exists());
    let bundle = std::fs::read_dir(root.join("config").join("projects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .expect("exactly one bundle directory");
    assert!(
        bundle.join("osdk.lock").exists(),
        "bundle should carry its own lock"
    );
    let lock_body = std::fs::read_to_string(bundle.join("osdk.lock")).unwrap();
    assert!(
        lock_body.starts_with("schema = "),
        "bundle lock must declare a schema version: {lock_body}"
    );

    let removed = isolated(root)
        .arg("project")
        .arg("remove")
        .arg(project.as_path())
        .current_dir(root)
        .output()
        .unwrap();
    assert!(removed.status.success(), "{removed:?}");
    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert!(items.is_empty(), "binding removed: {items:?}");
}

#[test]
fn removed_project_root_is_reported_missing_but_does_not_break_other_cwds() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("bound-project");
    std::fs::create_dir_all(&project).unwrap();
    let status = isolated(root)
        .arg("project")
        .arg("add")
        .arg(project.as_path())
        .current_dir(root)
        .output()
        .unwrap()
        .status;
    assert!(status.success());

    // The project tree disappears; the binding becomes "missing".
    std::fs::remove_dir_all(&project).unwrap();

    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["root_exists"], false);

    // A cwd with no binding and no local config simply has no project context.
    let plain = root.join("plain-dir");
    std::fs::create_dir_all(&plain).unwrap();
    let show = isolated(root)
        .arg("project")
        .arg("show")
        .current_dir(&plain)
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
}

#[test]
fn remove_is_dry_run_first_class() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("svc");
    std::fs::create_dir_all(&project).unwrap();
    let status = isolated(root)
        .arg("project")
        .arg("add")
        .arg(project.as_path())
        .current_dir(root)
        .output()
        .unwrap()
        .status;
    assert!(status.success());

    let dry = isolated(root)
        .arg("project")
        .arg("remove")
        .arg(project.as_path())
        .arg("--dry-run")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(dry.status.success(), "{dry:?}");
    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(items.len(), 1, "dry run must not delete");
}

#[test]
fn broken_binding_is_reported_not_silently_ignored() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("svc");
    std::fs::create_dir_all(&project).unwrap();
    let added = isolated(root)
        .arg("project")
        .arg("add")
        .arg(project.as_path())
        .current_dir(root)
        .output()
        .unwrap();
    assert!(added.status.success(), "{added:?}");

    // Corrupt the manifest of the bundle.
    let bundle = std::fs::read_dir(root.join("config").join("projects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .expect("exactly one bundle directory");
    std::fs::write(bundle.join("project.toml"), "= not toml =").unwrap();

    let show = isolated(root)
        .arg("project")
        .arg("show")
        .arg(project.as_path())
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        !show.status.success(),
        "broken selected binding must hard-fail"
    );
}

#[test]
fn relocate_into_an_already_bound_target_is_refused_and_leaves_both_intact() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let a = root.join("alpha");
    let b = root.join("beta");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    for p in [&a, &b] {
        assert!(isolated(root)
            .arg("project")
            .arg("add")
            .arg(p)
            .current_dir(root)
            .output()
            .unwrap()
            .status
            .success());
    }

    // alpha -> beta: beta is already bound, so this must fail and touch nothing.
    let rel = isolated(root)
        .arg("project")
        .arg("relocate")
        .arg(&a)
        .arg(&b)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        !rel.status.success(),
        "must refuse a colliding relocate: {rel:?}"
    );

    // Both bindings survive; their recorded roots are unchanged.
    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(items.len(), 2, "refused relocate must not drop a binding");
}

#[test]
fn concurrent_add_same_project_leaves_one_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("svc");
    std::fs::create_dir_all(&project).unwrap();

    // Ten parallel `project add` calls racing on the same root.
    let mut children = Vec::new();
    for _ in 0..10 {
        let c = isolated(root)
            .arg("project")
            .arg("add")
            .arg(&project)
            .current_dir(root)
            .spawn()
            .unwrap();
        children.push(c);
    }
    for mut c in children {
        c.wait().unwrap();
    }
    // add is idempotent (re-binding is allowed and does not overwrite), so all
    // may exit 0; the contract is that the store ends up with exactly one
    // complete bundle, never a torn or duplicated one.
    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(items.len(), 1, "no duplicate bundle");
    let bundles = std::fs::read_dir(root.join("config").join("projects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect::<Vec<_>>();
    assert_eq!(bundles.len(), 1);
    for f in ["project.toml", "osdk.toml", "osdk.lock"] {
        assert!(bundles[0].join(f).is_file(), "missing {f}");
    }
}

#[test]
#[cfg(windows)]
fn bind_via_junction_resolves_to_target_canonical_root() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real-project");
    std::fs::create_dir_all(&real).unwrap();
    let link = temp.path().join("alias-link");
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .output()
        .unwrap();
    if !out.status.success() {
        eprintln!(
            "junction creation not permitted here, skipping: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let add = isolated(temp.path())
        .arg("project")
        .arg("add")
        .arg(&link)
        .current_dir(temp.path())
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    let show = isolated(temp.path())
        .arg("project")
        .arg("show")
        .arg(&link)
        .arg("--json")
        .current_dir(temp.path())
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    let root = json["root"].as_str().unwrap();
    assert!(
        root.replace('/', "\\").contains("real-project"),
        "root must canonicalize through the junction: {root}"
    );
}

#[test]
fn bind_under_a_long_chinese_path_still_resolves() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let deep = root
        .join("非常长的项目路径")
        .join("一层")
        .join("二层")
        .join("我的服务 svc");
    std::fs::create_dir_all(&deep).unwrap();
    let add = isolated(root)
        .arg("project")
        .arg("add")
        .arg(&deep)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    let show = isolated(root)
        .arg("project")
        .arg("show")
        .current_dir(&deep)
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("external"), "must select the binding: {text}");
}

#[test]
fn relocate_racing_remove_leaves_store_consistent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("svc");
    let moved = root.join("svc-moved");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&moved).unwrap();
    assert!(isolated(root)
        .arg("project")
        .arg("add")
        .arg(&project)
        .current_dir(root)
        .output()
        .unwrap()
        .status
        .success());

    // Half the processes relocate, half remove, racing on the same bundle.
    let mut children = Vec::new();
    for i in 0..6 {
        let c = if i % 2 == 0 {
            isolated(root)
                .arg("project")
                .arg("relocate")
                .arg(&project)
                .arg(&moved)
                .current_dir(root)
                .spawn()
                .unwrap()
        } else {
            isolated(root)
                .arg("project")
                .arg("remove")
                .arg(&project)
                .current_dir(root)
                .spawn()
                .unwrap()
        };
        children.push(c);
    }
    for mut c in children {
        c.wait().unwrap();
    }

    // The store must not be left half-registered: either the bundle is gone,
    // or it is a complete bundle at the moved root; never a dangling entry.
    let list = isolated(root)
        .arg("project")
        .arg("list")
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert!(items.len() <= 1, "at most one binding survives: {items:?}");
    for item in &items {
        let root = item["root"].as_str().unwrap().replace('/', "\\");
        assert!(
            root.contains("svc-moved"),
            "surviving binding must be the relocated one: {root}"
        );
    }
}

#[test]
fn project_path_show_from_child_reports_selected_binding_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    let nested = project.join("nested/child");
    std::fs::create_dir_all(&nested).unwrap();
    let add = isolated(root)
        .args(["project", "add", "--json"])
        .arg(&project)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    let added: serde_json::Value = serde_json::from_slice(&add.stdout).unwrap();
    for path in [".", ".."] {
        let show = isolated(root)
            .args(["project", "show", path, "--json"])
            .current_dir(&nested)
            .output()
            .unwrap();
        assert!(show.status.success(), "{show:?}");
        let row: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
        assert_eq!(row["source"], "external");
        assert_eq!(row["root"], added["root"]);
        assert_eq!(row["binding_dir"], added["binding_dir"]);
        assert_eq!(
            row["lock_path"],
            format!(
                "{}{}osdk.lock",
                added["binding_dir"].as_str().unwrap(),
                std::path::MAIN_SEPARATOR
            )
        );
    }
}

#[test]
fn project_path_add_and_relocate_reject_files_without_changing_bindings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = root.join("ordinary-file");
    std::fs::write(&file, "keep me").unwrap();
    let add_file = isolated(root)
        .args(["project", "add"])
        .arg(&file)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!add_file.status.success(), "{add_file:?}");
    assert!(String::from_utf8_lossy(&add_file.stderr).contains("directory"));
    let project = root.join("repo");
    std::fs::create_dir(&project).unwrap();
    let add = isolated(root)
        .args(["project", "add", "--json"])
        .arg(&project)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    let relocate = isolated(root)
        .args(["project", "relocate"])
        .arg(&project)
        .arg(&file)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!relocate.status.success(), "{relocate:?}");
    let list = isolated(root)
        .args(["project", "list", "--json"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["root"],
        dunce::canonicalize(&project).unwrap().to_str().unwrap()
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me");
}

#[test]
fn bundle_publication_never_overwrites_unregistered_contents() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("repo");
    std::fs::create_dir(&project).unwrap();
    let bundle = osdk_core::project::binding_dir_for_root(
        &root.join("config"),
        &dunce::canonicalize(&project).unwrap(),
    );
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("osdk.toml"), "# user recovery copy\n").unwrap();
    let add = isolated(root)
        .args(["project", "add"])
        .arg(&project)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!add.status.success(), "{add:?}");
    assert_eq!(
        std::fs::read_to_string(bundle.join("osdk.toml")).unwrap(),
        "# user recovery copy\n"
    );
    assert!(!bundle.join("project.toml").exists());
    assert!(!bundle.join("osdk.lock").exists());
}

#[test]
fn bundle_publication_failed_relocate_keeps_source_complete() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let old = root.join("old");
    let new = root.join("new");
    std::fs::create_dir(&old).unwrap();
    std::fs::create_dir(&new).unwrap();
    let add = isolated(root)
        .args(["project", "add", "--json"])
        .arg(&old)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    let row: serde_json::Value = serde_json::from_slice(&add.stdout).unwrap();
    let source = std::path::Path::new(row["binding_dir"].as_str().unwrap());
    let names = ["project.toml", "osdk.toml", "osdk.lock"];
    let original: Vec<_> = names
        .iter()
        .map(|name| std::fs::read(source.join(name)).unwrap())
        .collect();
    let destination = osdk_core::project::binding_dir_for_root(
        &root.join("config"),
        &dunce::canonicalize(&new).unwrap(),
    );
    // A directory at a file destination makes the old per-file move fail
    // after it has already moved the source manifest.
    std::fs::create_dir_all(destination.join("osdk.toml")).unwrap();
    std::fs::write(destination.join("osdk.toml/keep"), "untouched").unwrap();
    let relocate = isolated(root)
        .args(["project", "relocate"])
        .arg(&old)
        .arg(&new)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!relocate.status.success(), "{relocate:?}");
    for (name, contents) in names.iter().zip(original) {
        assert_eq!(
            std::fs::read(source.join(name)).unwrap(),
            contents,
            "{name}"
        );
    }
    assert!(!destination.join("project.toml").exists());
    assert_eq!(
        std::fs::read_to_string(destination.join("osdk.toml/keep")).unwrap(),
        "untouched"
    );
    let show = isolated(root)
        .args(["project", "show", "--json"])
        .arg(&old)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let selected: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(selected["source"], "external");
}

#[test]
fn task_deps_and_run_keep_waiting_prerequisites_before_their_dependents() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    let nested = project.join("apps/service");
    std::fs::create_dir_all(&nested).unwrap();
    let cli = |args: &[&str]| {
        isolated(root)
            .args(args)
            .current_dir(&nested)
            .output()
            .unwrap()
    };
    let add = cli(&["project", "add", "../.."]);
    assert!(add.status.success(), "{add:?}");
    let config = only_bundle_dir(root).join("osdk.toml");
    std::fs::write(
        &config,
        r#"[tasks]
generate = { run = "echo generate", wait_for = ["fmt"] }
build = { run = "echo build", depends = ["generate"] }
format = { run = "echo format", alias = ["fmt"] }
ci = { run = "echo ci", depends = ["build", "format"] }
"#,
    )
    .unwrap();

    let preview = cli(&["task", "deps", "ci"]);
    assert!(preview.status.success(), "{preview:?}");
    assert_eq!(
        String::from_utf8_lossy(&preview.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["1. format", "2. generate", "3. build", "4. ci"]
    );
    let run = cli(&["run", "ci"]);
    assert!(run.status.success(), "{run:?}");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["format", "generate", "build", "ci"]
    );

    let update = cli(&["task", "add", "generate", "--run", "exit 23"]);
    assert!(update.status.success(), "{update:?}");
    let failed = cli(&["run", "ci"]);
    assert_eq!(failed.status.code(), Some(23), "{failed:?}");
    assert_eq!(String::from_utf8_lossy(&failed.stdout).trim_end(), "format");
}

#[test]
fn task_edits_validate_the_inherited_bundle_before_replacing_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let cli = |args: &[&str]| {
        isolated(root)
            .args(args)
            .current_dir(&project)
            .output()
            .unwrap()
    };
    let add = cli(&["project", "add", "."]);
    assert!(add.status.success(), "{add:?}");
    let parent = root.join("osdk.toml");
    let base = r#"[tasks]
ci = { run = "echo parent", alias = ["check"] }
build = { file = "build.sh" }
"#;
    std::fs::write(&parent, base).unwrap();
    let config = only_bundle_dir(root).join("osdk.toml");
    let original = r#"extends = "../osdk.toml"
tasks = { ci = { run = "echo child", alias = [] }, check = "echo check" }
"#;
    std::fs::write(&config, original).unwrap();

    for (args, expected) in [
        (
            &["task", "add", "build", "--run", "echo replace"][..],
            "`run` and `file`",
        ),
        (&["task", "rm", "ci"][..], "alias `check`"),
    ] {
        let rejected = cli(args);
        assert!(!rejected.status.success(), "{rejected:?}");
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains(expected),
            "{rejected:?}"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    }

    // Once the conflicting child task is gone, removing the override can
    // safely restore both the parent's body and its alias.
    for name in ["check", "ci"] {
        let removed = cli(&["task", "rm", name]);
        assert!(removed.status.success(), "{removed:?}");
    }
    let alias = cli(&["run", "check"]);
    assert!(alias.status.success(), "{alias:?}");
    assert_eq!(String::from_utf8_lossy(&alias.stdout).trim_end(), "parent");
    assert_eq!(std::fs::read_to_string(&parent).unwrap(), base);
    assert!(!project.join("osdk.toml").exists());
}

#[test]
fn task_rm_can_edit_an_inline_tasks_table_in_the_selected_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    let nested = project.join("src");
    std::fs::create_dir_all(&nested).unwrap();
    let cli = |args: &[&str]| {
        isolated(root)
            .args(args)
            .current_dir(&nested)
            .output()
            .unwrap()
    };
    let add = cli(&["project", "add", ".."]);
    assert!(add.status.success(), "{add:?}");
    let config = only_bundle_dir(root).join("osdk.toml");
    let original = r#"tasks = { build = "echo build", lint = { run = "echo lint", alias = ["check"] } } # tasks

[settings]
lang = "en"
"#;
    std::fs::write(&config, original).unwrap();
    let removed = cli(&["task", "rm", "build"]);
    assert!(removed.status.success(), "{removed:?}");
    let remaining = original.replace(r#" build = "echo build","#, "");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), remaining);
    let missing = cli(&["task", "rm", "build"]);
    assert!(!missing.status.success(), "{missing:?}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), remaining);
    let alias = cli(&["run", "check"]);
    assert!(alias.status.success(), "{alias:?}");
    assert_eq!(String::from_utf8_lossy(&alias.stdout).trim_end(), "lint");
    let removed = cli(&["task", "rm", "lint"]);
    assert!(removed.status.success(), "{removed:?}");
    let final_doc: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert!(!final_doc.contains_key("tasks"));
    assert_eq!(final_doc["settings"]["lang"].as_str(), Some("en"));
    assert!(!project.join("osdk.toml").exists());
    assert!(!nested.join("osdk.toml").exists());
}

#[test]
fn task_add_and_rm_edit_the_bundle_not_a_shadow_local_config() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("proj");
    std::fs::create_dir_all(&project).unwrap();

    let add = isolated(root)
        .args(["project", "add"])
        .arg(&project)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");

    let bundle = only_bundle_dir(root);
    let bundle_config = bundle.join("osdk.toml");
    let original = r#"[tasks.prepare]
run = "echo prepare"

[tasks.ci]
run = "echo ci-v1"
depends = ["prepare"]
description = "CI checks"
alias = ["check"]
run_post = "echo cleanup"

[tasks.lint]
run = "echo lint"
"#;
    std::fs::write(&bundle_config, original).unwrap();

    // The project selects the external binding; nothing lives in its tree.
    let show = isolated(root)
        .args(["project", "show", "--json"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let shown: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(shown["source"], "external");
    assert_eq!(
        shown["config_path"].as_str(),
        Some(bundle_config.to_str().unwrap())
    );

    let run_cli = |args: &[&str]| {
        isolated(root)
            .args(args)
            .current_dir(&project)
            .output()
            .unwrap()
    };

    // A new task named after an active alias would make the entire config
    // unloadable. Reject it before writing, then allow the canonical update.
    let conflict = run_cli(&["task", "add", "check", "--run", "echo replacement"]);
    assert!(!conflict.status.success(), "{conflict:?}");
    let error = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        error.contains("alias `check`") && error.contains("`ci`"),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(&bundle_config).unwrap(), original);
    assert!(!project.join("osdk.toml").exists());

    // Updating ci.run must write the bundle config in place.
    let updated = run_cli(&["task", "add", "ci", "--run", "echo ci-v2"]);
    assert!(updated.status.success(), "{updated:?}");
    let stdout = String::from_utf8_lossy(&updated.stdout);
    assert!(
        stdout.contains(bundle_config.to_str().unwrap()),
        "success message must name the bundle config: {stdout}"
    );
    assert!(
        !project.join("osdk.toml").exists(),
        "task add must not create a shadow local osdk.toml"
    );

    // The binding stays the selected source with the same config path.
    let show = isolated(root)
        .args(["project", "show", "--json"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let shown: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(shown["source"], "external");
    assert_eq!(
        shown["config_path"].as_str(),
        Some(bundle_config.to_str().unwrap())
    );

    let saved = std::fs::read_to_string(&bundle_config).unwrap();
    assert!(
        saved.contains("[tasks.ci]"),
        "ci must stay a table: {saved}"
    );
    assert!(saved.contains("run = \"echo ci-v2\""), "{saved}");
    for retained in [
        "depends = [\"prepare\"]",
        "description = \"CI checks\"",
        "alias = [\"check\"]",
        "run_post = \"echo cleanup\"",
        "[tasks.prepare]",
        "[tasks.lint]",
    ] {
        assert!(saved.contains(retained), "missing {retained}: {saved}");
    }

    // Dependency order and teardown survive, the alias still resolves, and the
    // unrelated binding task is still runnable.
    let deps = run_cli(&["task", "deps", "ci"]);
    assert!(deps.status.success(), "{deps:?}");
    assert_eq!(
        String::from_utf8_lossy(&deps.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["1. prepare", "2. ci"]
    );
    for task in ["ci", "check"] {
        let out = run_cli(&["run", task]);
        assert!(out.status.success(), "{task}: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .collect::<Vec<_>>(),
            ["prepare", "ci-v2", "cleanup"]
        );
    }
    let lint = run_cli(&["run", "lint"]);
    assert!(lint.status.success(), "{lint:?}");
    assert_eq!(String::from_utf8_lossy(&lint.stdout).trim_end(), "lint");

    // Removal edits the same bundle file and never touches the project tree.
    let removed = run_cli(&["task", "rm", "lint"]);
    assert!(removed.status.success(), "{removed:?}");
    assert!(
        String::from_utf8_lossy(&removed.stdout).contains(bundle_config.to_str().unwrap()),
        "{removed:?}"
    );
    assert!(!project.join("osdk.toml").exists());
    let saved = std::fs::read_to_string(&bundle_config).unwrap();
    assert!(
        !saved.contains("[tasks.lint]"),
        "lint must be removed: {saved}"
    );
    assert!(saved.contains("[tasks.ci]"), "ci must survive: {saved}");

    let gone = run_cli(&["run", "lint"]);
    assert!(
        !gone.status.success(),
        "removed task must be unknown: {gone:?}"
    );
    let still_there = run_cli(&["run", "ci"]);
    assert!(still_there.status.success(), "{still_there:?}");
    assert_eq!(
        String::from_utf8_lossy(&still_there.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["prepare", "ci-v2", "cleanup"]
    );
}
