//! Real task groups must make progress together and preserve child lifecycles.
use std::process::Command;

#[test]
fn grouped_tasks_share_preparation_and_execute_concurrently() {
    check_concurrent_group("");
}

#[test]
fn grouped_tasks_ignore_wait_for_targets_outside_the_plan() {
    check_concurrent_group(r#"wait_for = ["missing"]"#);
}

fn check_concurrent_group(ordering: &str) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("home")).unwrap();
    std::fs::write(
        root.join("osdk.toml"),
        r#"
[tasks.prepare]
lua = 'assert(not exists("prepared")); write("prepared", "once")'
[tasks.left]
ORDERING
depends = ["prepare"]
timeout = "5s"
lua = 'assert(exists("prepared")); write("left", "ready"); while not exists("right") do end'
run_post = [{ tasks = ["cleanup"] }]
[tasks.right]
depends = ["prepare"]
timeout = "5s"
lua = 'assert(exists("prepared")); write("right", "ready"); while not exists("left") do end'
[tasks.cleanup]
lua = 'write("cleaned", "done")'
[tasks.all]
run = [{ tasks = ["left", "right"] }]
"#
        .replace("ORDERING", ordering),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_osdk"))
        .args(["run", "all"])
        .current_dir(root)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("OSDK_CONFIG_DIR", root.join("config"))
        .env("OSDK_DATA_DIR", root.join("data"))
        .env("OSDK_CACHE_DIR", root.join("cache"))
        .env("OSDK_STORE_DIR", root.join("store"))
        .env("OSDK_INSTALL_DIR", root.join("installs"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for file in ["prepared", "left", "right", "cleaned"] {
        assert!(root.join(file).is_file(), "{file}");
    }
}

#[test]
fn hand_built_plans_keep_their_group_order_without_serialized_definitions() {
    use osdk_core::tasks::runner::{execute, plan, Plan, Spawner};
    use osdk_core::tasks::TaskSet;
    use std::path::Path;

    struct Recorder(Vec<String>);
    impl Spawner for Recorder {
        fn run(
            &mut self,
            task: &str,
            _: &[String],
            _: &str,
            _: &Path,
        ) -> osdk_core::error::Result<i32> {
            self.0.push(task.to_owned());
            Ok(0)
        }

        fn run_argv(&mut self, _: &str, _: &[String], _: &Path) -> osdk_core::error::Result<i32> {
            unreachable!()
        }
    }

    let mut set = TaskSet::default();
    set.apply(
        toml::from_str(
            r#"
a = { run = "a", wait_for = ["b"] }
b = "b"
all = { run = [{ tasks = ["a", "b"] }] }
"#,
        )
        .unwrap(),
    )
    .unwrap();
    let Plan { root, mut steps } = plan(&set, "all").unwrap();
    steps.sort_by_key(|task| task.name != "b");
    for task in &mut steps {
        task.definition.clear();
    }
    let mut recorder = Recorder(Vec::new());
    execute(&Plan { root, steps }, Path::new("."), &mut recorder).unwrap();
    assert_eq!(recorder.0, ["b", "a"]);
}
