//! Task execution: dependency order, parallel steps, and the task environment.
//!
//! Three decisions here are worth stating, because each replaces something that
//! looks simpler but is wrong:
//!
//! - **osdk injects the task environment itself; it does not pass `-NoProfile`.**
//!   mise suppresses the PowerShell profile so a stale activation snippet cannot
//!   shadow the task's own tools. That reasoning does not transfer: osdk's shims
//!   live on the persistent PATH, but `JAVA_HOME`/`GOROOT`-style exports come
//!   from the `hook-env` profile hook, so suppressing the profile would silently
//!   drop them and leave tools excluded by `ShimSettings` unreachable. Instead
//!   the runner computes the same delta `hook-env` would and hands it to the
//!   child, then sets [`TASK_MARKER`] so a profile hook that does run knows to
//!   stand down rather than layer a second activation on top.
//! - **Steps never rely on `&`.** Its meaning is not portable (see `tasks`), so
//!   "keep going" and "run these together" are explicit step kinds instead.
//! - **The whole graph is validated before the first command runs.** A typo in
//!   `depends` should not surface halfway through a pipeline that has already
//!   written files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};
use crate::tasks::{RunStep, TaskDef, TaskSet};

/// Set for every task process so an `osdk activate` hook can skip itself.
///
/// Without this the profile hook would recompute and re-prepend an activation on
/// top of the one the runner just injected -- harmless in the common case, but
/// it would let an outer stale snippet win over the task's own declaration.
pub const TASK_MARKER: &str = "OSDK_TASK";

/// Names the task's own identity, for scripts that want to know.
pub const TASK_NAME_VAR: &str = "OSDK_TASK_NAME";

/// The project root the task runs for, which bounds where [`TASK_MARKER`]
/// applies.
///
/// The marker is inherited by everything the task starts, and some of that
/// outlives it or wanders off: an editor opened by a task, a tmux server, an
/// interactive shell. A bare marker made the prompt hook stand down in every
/// directory of such a shell for good, so `cd` into another project never
/// activated it. The hook stands down only inside this root and drops the
/// markers once the shell leaves it.
pub const TASK_ROOT_VAR: &str = "OSDK_TASK_ROOT";

/// What the runner decided to do, without doing it.
///
/// `osdk run --dry-run` renders this, and the tests assert on it: checking the
/// plan is how the ordering and shell-selection rules get verified without
/// spawning a process per case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The resolved name of the requested task.
    pub root: String,
    /// Tasks in execution order, dependencies first.
    pub steps: Vec<PlannedTask>,
}

impl Plan {
    /// Only the task named on the command line records and compares its
    /// arguments. Dependencies and group members use their own run records
    /// because they execute without those arguments.
    pub fn freshness_inputs<'a>(
        &self,
        task: &'a PlannedTask,
        config_root: &'a Path,
        arguments: &'a super::args::Values,
    ) -> super::freshness::Inputs<'a> {
        super::freshness::Inputs {
            root: config_root,
            name: &task.name,
            sources: &task.sources,
            outputs: &task.outputs,
            freshness: task.freshness,
            definition: &task.definition,
            arguments: (task.name == self.root).then_some(arguments),
        }
    }
}

/// One task's resolved commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub name: String,
    /// Explicit `[tools]` keys required before this task runs.
    pub tools: Vec<String>,
    pub dir: Option<String>,
    pub commands: Vec<PlannedStep>,
    /// Wall-clock limit for each command in this task.
    pub timeout: Option<std::time::Duration>,
    /// Teardown steps, run after `commands` even when they failed.
    pub post: Vec<PlannedStep>,
    /// Input globs, for the freshness check.
    pub sources: Vec<String>,
    /// Output globs, for the freshness check.
    pub outputs: Vec<String>,
    /// How to compare inputs.
    pub freshness: crate::tasks::freshness::Freshness,
    /// Serialized definition, so editing a command invalidates a cached result.
    pub definition: String,
    /// Whether the top-level walk executes this task in its own right.
    ///
    /// A task reached only through a `{ tasks = [...] }` step still has to be
    /// *planned* -- the step looks its commands up here -- but it must not also
    /// run as an ordinary prerequisite, or it executes twice. Prerequisites and
    /// the root itself are `true`; entries present purely to be referenced are
    /// `false`.
    pub standalone: bool,
    /// Ordered dependency closure, excluding this task.
    pub prerequisites: Vec<String>,
    /// Whether this task declares a hint. It only affects groups in which
    /// the target is also scheduled.
    pub has_ordering_constraint: bool,
}

/// A single resolved step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedStep {
    /// Run one command through the shell.
    Command {
        shell: Vec<String>,
        command: String,
        ignore_error: bool,
    },
    /// Run these tasks concurrently, then continue.
    Parallel { tasks: Vec<String> },
    /// Exec a program directly, no shell involved.
    Argv {
        argv: Vec<String>,
        ignore_error: bool,
    },
    /// Evaluate Lua from an inline declaration or a `.lua` task file.
    #[cfg(feature = "scripts")]
    Lua { source: String },
    /// Read and evaluate a `.lua` task file with the embedded interpreter.
    #[cfg(feature = "scripts")]
    LuaFile { path: PathBuf },
}

/// The interpreter used when neither the task nor `[task]` names one.
///
/// `cmd /c` on Windows rather than `sh -c`: requiring `sh` would mean requiring
/// Git for Windows or Cygwin, which contradicts osdk's "installs and works"
/// premise. Note that a developer machine may well *have* `sh` on PATH -- it can
/// even be one of osdk's own shims -- which is exactly why picking it as the
/// default is a trap: it would work here and fail on a clean machine.
pub fn default_shell() -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd".into(), "/c".into()]
    } else {
        vec!["sh".into(), "-c".into()]
    }
}

/// A command running `script` through `shell` (program plus its arguments).
///
/// cmd.exe does not split its command line by the MSVC rules Rust's argument
/// quoting targets, so the script `echo "a b"` arrived as `"echo \"a b\""` and
/// cmd printed the backslashes. For cmd the script is passed raw instead,
/// inside one pair of quotes that `/S` makes cmd strip unconditionally -- the
/// `/s /c "<script>"` form Node uses for `shell: true` -- so cmd sees the
/// text exactly as written in `osdk.toml`.
pub(crate) fn shell_command(shell: &[String], script: &str) -> Result<Command> {
    let (program, args) = shell
        .split_first()
        .ok_or_else(|| Error::config("`shell` must name an interpreter"))?;
    let mut child = Command::new(program);
    #[cfg(windows)]
    if let Some((switch, leading)) = args.split_last().filter(|(switch, _)| {
        switch.eq_ignore_ascii_case("/c")
            && Path::new(program)
                .file_stem()
                .is_some_and(|stem| stem.eq_ignore_ascii_case("cmd"))
    }) {
        use std::os::windows::process::CommandExt;
        child
            .args(leading)
            .arg("/s")
            .arg(switch)
            .raw_arg(format!("\"{script}\""));
        return Ok(child);
    }
    child.args(args).arg(script);
    Ok(child)
}

/// Split a `shell` setting like `pwsh -Command` into program plus arguments.
///
/// Deliberately whitespace-splitting rather than shell-parsing: a shell setting
/// with quoting in it is a sign the user wants a script file, not a one-liner,
/// and pretending to parse quotes here would only fail in subtler ways.
fn parse_shell(spec: &str) -> Result<Vec<String>> {
    let parts: Vec<String> = spec.split_whitespace().map(str::to_string).collect();
    if parts.is_empty() {
        return Err(Error::config("`shell` must name an interpreter"));
    }
    Ok(parts)
}

/// Resolve the interpreter for one task.
fn shell_for(def: &TaskDef, set: &TaskSet) -> Result<Vec<String>> {
    if let Some(spec) = def.shell.as_deref().or(set.config.shell.as_deref()) {
        return parse_shell(spec);
    }
    Ok(default_shell())
}

/// Resolve waits while the complete alias map is available. The plan may
/// omit the winning alias owner, or visit a shadowed declaration last.
/// Keep the written names too: both the declaration and its effective
/// targets contribute to the freshness key.
fn planned_definition(set: &TaskSet, name: &str, def: &TaskDef) -> String {
    // A later layer may retire an alias even if the original task remains.
    // Preserve any other aliases that are still owned by this task.
    let active_alias: Vec<_> = def
        .alias
        .iter()
        .map(String::as_str)
        .filter(|alias| set.resolve(alias) == Some(name))
        .collect();
    let active_alias = (active_alias.len() != def.alias.len()).then_some(active_alias);
    let resolved_wait_for: Vec<_> = def
        .wait_for
        .iter()
        .filter_map(|name| set.resolve(name))
        .collect();
    let resolved_wait_for = (resolved_wait_for != def.wait_for).then_some(resolved_wait_for);
    if resolved_wait_for.is_none() && active_alias.is_none() {
        return toml::to_string(def).unwrap_or_default();
    }

    #[derive(serde::Serialize)]
    struct Resolved<'a> {
        #[serde(flatten)]
        task: &'a TaskDef,
        #[serde(skip_serializing_if = "Option::is_none")]
        resolved_wait_for: Option<Vec<&'a str>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        active_alias: Option<Vec<&'a str>>,
    }
    toml::to_string(&Resolved {
        task: def,
        active_alias,
        resolved_wait_for,
    })
    .unwrap_or_default()
}

/// Build the execution plan for `root`.
///
/// Validation happens here, before any process starts: unknown references and
/// dependency cycles are reported as errors rather than discovered mid-run.
pub fn plan(set: &TaskSet, root: &str) -> Result<Plan> {
    let Some(root_name) = set.resolve(root) else {
        // A task filtered out by `when` is not "unknown" -- saying so would send
        // the reader to check their spelling instead of the filter.
        if let Some(reason) = set.exclusion_reason(root) {
            return Err(Error::other(format!(
                "task `{root}` is not available on this platform ({reason})"
            )));
        }
        return Err(Error::other(format!("unknown task `{root}`")));
    };

    let missing = set.unknown_references();
    if let Some((task, reference)) = missing.first() {
        return Err(Error::config(format!(
            "task `{task}` references unknown task `{reference}`"
        )));
    }

    let windows = cfg!(windows);
    let mut order = set.execution_order(root)?;
    set.apply_wait_for(&mut order);

    // Tasks named by a `{ tasks = [...] }` step are not prerequisites, so
    // `execution_order` does not include them -- it only follows `depends`.
    // They still have to be planned: `execute` looks their commands up in the
    // plan, and a lookup that misses would skip the whole parallel step without
    // a word, reporting success. Their own dependencies come along too.
    let standalone: std::collections::BTreeSet<String> = order.iter().cloned().collect();
    let mut pending: Vec<String> = order.clone();
    while let Some(name) = pending.pop() {
        let Some(def) = set.tasks.get(&name) else {
            continue;
        };
        // `run_post` can reference tasks too, and a reference the plan does not
        // contain gets silently skipped at execution time -- the same failure
        // mode parallel steps had. Both lists feed the walk.
        for step in def.steps_for(windows).into_iter().chain(def.post_steps()) {
            let RunStep::Parallel { tasks } = step else {
                continue;
            };
            for referenced in tasks {
                let Some(target) = set.resolve(&referenced) else {
                    continue;
                };
                if order.iter().any(|planned| planned == target) {
                    continue;
                }
                let target = target.to_string();
                for dependency in set.execution_order(&target)? {
                    if !order.iter().any(|planned| planned == &dependency) {
                        order.push(dependency.clone());
                        pending.push(dependency);
                    }
                }
            }
        }
    }

    let mut steps = Vec::new();
    for name in order {
        let def = set
            .tasks
            .get(&name)
            .ok_or_else(|| Error::other(format!("unknown task `{name}`")))?;
        let shell = shell_for(def, set)?;
        let mut commands = Vec::new();
        // Lua files use the embedded interpreter and therefore inherit exactly
        // the same host API, arguments, environment, and timeout as inline Lua.
        // Other files become argv steps, never shell strings: their paths often
        // contain spaces, especially on Windows.
        if let Some(file) = def.file.as_ref().filter(|path| !path.trim().is_empty()) {
            let path = Path::new(file);
            if crate::tasks::files::is_lua(path) {
                #[cfg(feature = "scripts")]
                commands.push(PlannedStep::LuaFile {
                    path: path.to_path_buf(),
                });
                #[cfg(not(feature = "scripts"))]
                return Err(Error::config(format!(
                    "task `{name}`: Lua file tasks need the `scripts` feature, which this build \
                     does not have; use another script format, or a build with scripting enabled"
                )));
            } else {
                commands.push(PlannedStep::Argv {
                    argv: crate::tasks::files::launch_argv(path),
                    ignore_error: false,
                });
            }
        }
        #[cfg(feature = "scripts")]
        if let Some(source) = def.lua.as_ref().filter(|s| !s.trim().is_empty()) {
            commands.push(PlannedStep::Lua {
                source: source.clone(),
            });
        }
        for step in def.steps_for(windows) {
            match step {
                RunStep::Parallel { tasks } => commands.push(PlannedStep::Parallel {
                    tasks: tasks
                        .into_iter()
                        .map(|name| set.resolve(&name).unwrap_or(&name).to_string())
                        .collect(),
                }),
                RunStep::Argv { argv, ignore_error } => {
                    commands.push(PlannedStep::Argv { argv, ignore_error })
                }
                other => {
                    let command = other
                        .command()
                        .expect("non-parallel step always carries a command")
                        .to_string();
                    commands.push(PlannedStep::Command {
                        shell: shell.clone(),
                        command,
                        ignore_error: other.ignore_error(),
                    });
                }
            }
        }
        let mut post = Vec::new();
        for step in def.post_steps() {
            match step {
                RunStep::Parallel { tasks } => post.push(PlannedStep::Parallel {
                    tasks: tasks
                        .into_iter()
                        .map(|name| set.resolve(&name).unwrap_or(&name).to_string())
                        .collect(),
                }),
                RunStep::Argv { argv, ignore_error } => {
                    post.push(PlannedStep::Argv { argv, ignore_error })
                }
                other => post.push(PlannedStep::Command {
                    shell: shell.clone(),
                    command: other
                        .command()
                        .expect("non-parallel step always carries a command")
                        .to_string(),
                    ignore_error: other.ignore_error(),
                }),
            }
        }

        let prerequisites = set
            .execution_order(&name)?
            .into_iter()
            .filter(|dependency| dependency != &name)
            .collect();
        steps.push(PlannedTask {
            prerequisites,
            has_ordering_constraint: !def.wait_for.is_empty(),
            timeout: def
                .timeout
                .as_deref()
                .and_then(crate::tasks::tree::parse_duration),
            post,
            standalone: standalone.contains(&name),
            sources: def.sources.clone(),
            outputs: def.outputs.clone(),
            freshness: def.freshness,
            // Serializing the whole definition is what makes "I edited the
            // command" count as a change; comparing only input files would keep
            // serving a stale result after the task itself was rewritten.
            definition: planned_definition(set, &name, def),
            name,
            tools: def.tools.clone(),
            dir: def.dir.clone().or_else(|| set.config.dir.clone()),
            commands,
        });
    }
    Ok(Plan {
        root: root_name.to_owned(),
        steps,
    })
}

const JAVA_SNAPSHOT: [&str; 3] = [
    "OSDK_ORIG_JAVA_HOME",
    "OSDK_ORIG_JAVA_HOME_PRESENT",
    "OSDK_ORIG_JAVA_HOME_SET",
];

/// Ownership comes from the caller and the selected environment. Neither a
/// task nor a Lua exec override may supply a replacement list or Java snapshot.
pub(super) fn is_java_record(key: &str) -> bool {
    super::same_env_key(key, "OSDK_MANAGED_ENV")
        || JAVA_SNAPSHOT
            .iter()
            .any(|name| super::same_env_key(key, name))
}

/// Restore only variables an outer hook owned and this directory no longer
/// sets. Track a task-selected Java home so a nested invocation can undo it.
/// Keep removals distinct from empty values and preserve native strings.
#[derive(Clone, Default)]
pub(super) struct RestoredEnv(BTreeMap<String, Option<std::ffi::OsString>>);

impl RestoredEnv {
    pub(super) fn apply(&self, child: &mut Command) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => child.env(key, value),
                None => child.env_remove(key),
            };
        }
    }

    /// An explicit task or command value belongs to the caller. Keep other
    /// managed keys and their snapshots available to nested invocations.
    pub(super) fn release_java(&mut self) {
        let managed = self.read("OSDK_MANAGED_ENV").unwrap_or_default();
        let retained = managed
            .split(',')
            .filter(|name| !super::same_env_key(name, "JAVA_HOME"))
            .collect::<Vec<_>>()
            .join(",");
        self.0.insert(
            "OSDK_MANAGED_ENV".into(),
            (!retained.is_empty()).then(|| retained.into()),
        );
        for key in JAVA_SNAPSHOT {
            self.0.insert(key.into(), None);
        }
    }

    pub(super) fn read(&self, key: &str) -> Option<String> {
        match super::env_value(&self.0, key) {
            Some(value) => value.as_ref()?.to_str().map(str::to_owned),
            None => std::env::var(key).ok(),
        }
    }
}

/// Environment handed to every task process.
#[derive(Debug, Clone, Default)]
pub struct TaskEnv {
    /// Directories prepended to PATH, highest priority first.
    pub path_prepend: Vec<PathBuf>,
    /// Variables to set (`GOROOT`, `JAVA_HOME`, ...).
    pub set_vars: BTreeMap<String, String>,
}

impl TaskEnv {
    // Reconstruct the hook's unset list against the final activation layers.
    // Do this before task overrides so a nested osdk sees them as user values.
    fn restored(&self, task: Option<&TaskDef>) -> RestoredEnv {
        let previous = std::env::var("OSDK_MANAGED_ENV").unwrap_or_default();
        let mut kept = Vec::new();
        let mut edits = BTreeMap::new();
        for key in previous
            .split(',')
            .filter(|k| crate::activate::valid_env_name(k))
        {
            if super::env_value(&self.set_vars, key).is_some() {
                kept.push(if super::same_env_key(key, "JAVA_HOME") {
                    "JAVA_HOME"
                } else {
                    key
                });
                continue;
            }
            edits.insert(key.into(), crate::execution::original_env(key));
            for suffix in ["", "_SET", "_PRESENT"] {
                edits.insert(format!("OSDK_ORIG_{key}{suffix}"), None);
            }
            if super::same_env_key(key, "GOPROXY") {
                edits.insert(crate::execution::APPLIED_GOPROXY.into(), None);
            }
        }
        let explicit = task.is_some_and(|def| super::env_value(&def.env, "JAVA_HOME").is_some());
        let selected = super::env_value(&self.set_vars, "JAVA_HOME").is_some();
        if selected && !explicit && !kept.contains(&"JAVA_HOME") {
            // With no shell hook, this task is the first owner. Never replace
            // a snapshot inherited from a hook or a previous task.
            let original = std::env::var_os("JAVA_HOME");
            edits.insert(
                "OSDK_ORIG_JAVA_HOME_PRESENT".into(),
                Some(if original.is_some() { "1" } else { "0" }.into()),
            );
            edits.insert("OSDK_ORIG_JAVA_HOME".into(), original);
            edits.insert("OSDK_ORIG_JAVA_HOME_SET".into(), Some("1".into()));
            kept.push("JAVA_HOME");
        }
        if !edits.is_empty() || selected {
            let managed = (!kept.is_empty()).then(|| kept.join(",").into());
            edits.insert("OSDK_MANAGED_ENV".into(), managed);
        }
        let mut restored = RestoredEnv(edits);
        if explicit {
            restored.release_java();
        }
        restored
    }

    /// Shell, argv and Lua must agree on both the value and the part osdk
    /// owns. A task-supplied PATH belongs entirely to the task.
    fn path(
        &self,
        ambient: &str,
        task: Option<&TaskDef>,
    ) -> std::result::Result<(std::ffi::OsString, usize), std::env::JoinPathsError> {
        if let Some((_, value)) = task.and_then(|def| {
            def.env
                .iter()
                .rev()
                .find(|(key, _)| super::is_path_key(key))
        }) {
            return Ok((value.into(), 0));
        }
        let path = std::env::join_paths(
            self.path_prepend
                .iter()
                .cloned()
                .chain(std::env::split_paths(ambient)),
        )?;
        Ok((path, self.path_prepend.len()))
    }

    /// Apply this environment plus the task's own vars to a command.
    ///
    /// Order matters: the activation delta goes on first, the task's `env` last,
    /// so a task can override an exported variable when it means to.
    pub fn apply(
        &self,
        command: &mut Command,
        task: &TaskDef,
        name: &str,
        current_path: &str,
        root: &Path,
    ) {
        self.restored(Some(task)).apply(command);
        command.envs(
            self.set_vars
                .iter()
                .chain(&task.env)
                .filter(|(key, _)| !is_java_record(key)),
        );
        // Even with no prefix, the ambient path excludes any outer activation.
        if let Ok((path, prefix_len)) = self.path(current_path, Some(task)) {
            command.env("PATH", &path);
            crate::execution::apply_path_record(command, &path, prefix_len);
        }
        command.env(TASK_MARKER, "1");
        command.env(TASK_NAME_VAR, name);
        command.env(TASK_ROOT_VAR, dunce::simplified(root));
    }
}

/// Resolve a task's working directory against the config root.
pub fn resolve_dir(config_root: &Path, dir: Option<&str>) -> PathBuf {
    match dir {
        Some(dir) => {
            let candidate = Path::new(dir);
            if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                config_root.join(candidate)
            }
        }
        None => config_root.to_path_buf(),
    }
}

/// Outcome of running one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutcome {
    pub name: String,
    /// Exit code of the step that decided the outcome, 0 when every step passed.
    pub code: i32,
    /// Steps whose failure was tolerated because of `ignore_error`.
    pub tolerated_failures: Vec<String>,
    /// Whether freshness let this task be skipped entirely.
    pub skipped: bool,
}

/// How to launch tasks. Split out so tests can observe without spawning.
pub trait Spawner {
    /// Independent execution context for task groups; test spawners may stay serial.
    fn fork(&self) -> Option<Box<dyn Spawner + Send>> {
        None
    }

    /// Run one command, returning its exit code.
    fn run(&mut self, task: &str, shell: &[String], command: &str, dir: &Path) -> Result<i32>;

    /// Exec a program directly, bypassing the shell.
    fn run_argv(&mut self, task: &str, argv: &[String], dir: &Path) -> Result<i32>;

    /// Evaluate embedded Lua, returning the exit code it reports.
    #[cfg(feature = "scripts")]
    fn run_lua(&mut self, _task: &str, _source: &str, _dir: &Path) -> Result<i32> {
        Err(Error::other("this spawner cannot evaluate Lua"))
    }

    /// Evaluate a Lua task file using the same runtime as inline source.
    #[cfg(feature = "scripts")]
    fn run_lua_file(&mut self, task: &str, path: &Path, dir: &Path) -> Result<i32> {
        let source = std::fs::read_to_string(path).map_err(|error| Error::io(path, error))?;
        self.run_lua(task, &source, dir)
    }

    /// Set the wall-clock limit applying to subsequent calls.
    ///
    /// Passed out of band rather than as a parameter on every call so the
    /// trait stays small; the runner sets it once per task.
    fn set_timeout(&mut self, _limit: Option<std::time::Duration>) {}
}

/// Runs commands as real child processes.
#[derive(Clone)]
pub struct ProcessSpawner {
    /// Environment computed the way `hook-env` would, injected into every child.
    pub env: TaskEnv,
    /// Per-task definitions, needed for their own `env` blocks.
    pub defs: BTreeMap<String, TaskDef>,
    /// PATH as inherited by osdk itself.
    pub base_path: String,
    /// Wall-clock limit for the task currently running.
    pub timeout: Option<std::time::Duration>,
    /// Project root, exposed to scripts as `osdk.project_root`.
    pub project_root: PathBuf,
    /// Resolved task name and its parsed arguments, including argv boundaries.
    pub arguments: (String, super::args::Values),
}

impl ProcessSpawner {
    fn arguments_for(&self, task: &str) -> Option<&super::args::Values> {
        let (name, values) = &self.arguments;
        (name == task).then_some(values)
    }
}

impl Spawner for ProcessSpawner {
    fn fork(&self) -> Option<Box<dyn Spawner + Send>> {
        Some(Box::new(self.clone()))
    }

    fn set_timeout(&mut self, limit: Option<std::time::Duration>) {
        self.timeout = limit;
    }

    fn run(&mut self, task: &str, shell: &[String], command: &str, dir: &Path) -> Result<i32> {
        let program = shell
            .first()
            .ok_or_else(|| Error::config("`shell` must name an interpreter"))?;
        let mut child = shell_command(shell, command)?;
        child.current_dir(dir);
        if let Some(def) = self.defs.get(task) {
            self.env
                .apply(&mut child, def, task, &self.base_path, &self.project_root);
        }
        if let Some(arguments) = self.arguments_for(task) {
            child.envs(arguments.env_vars());
        }
        run_command_to_completion(task, program, child, self.timeout)
    }

    #[cfg(feature = "scripts")]
    fn run_lua(&mut self, task: &str, source: &str, dir: &Path) -> Result<i32> {
        use crate::tasks::script::{self, ScriptContext};

        // The script gets the same environment a spawned command would, so
        // `osdk.sh` inside it sees the project's tools -- otherwise the tier
        // would silently behave differently from the three below it.
        let mut env: BTreeMap<String, String> = self.env.set_vars.clone();
        if let Some(def) = self.defs.get(task) {
            for (key, value) in &def.env {
                super::set_script_env(&mut env, key.clone(), value.clone());
            }
        }
        env.retain(|key, _| !is_java_record(key));
        let arguments = self.arguments_for(task).cloned().unwrap_or_default();
        env.extend(arguments.env_vars());
        if let Ok((path, prefix_len)) = self.env.path(&self.base_path, self.defs.get(task)) {
            super::set_script_env(&mut env, "PATH".into(), path.to_string_lossy().into_owned());
            crate::execution::clear_mapped_path_record(&mut env);
            if let Some(record) = crate::execution::path_prefix_record(&path, prefix_len) {
                env.extend(
                    record
                        .into_iter()
                        .map(|(key, value)| (key.into(), value.to_string_lossy().into_owned())),
                );
            }
        }
        env.insert(TASK_MARKER.into(), "1".into());
        env.insert(TASK_NAME_VAR.into(), task.to_string());
        env.insert(
            TASK_ROOT_VAR.into(),
            dunce::simplified(&self.project_root)
                .to_string_lossy()
                .into_owned(),
        );

        let context = ScriptContext {
            dir: dir.to_path_buf(),
            project_root: self.project_root.clone(),
            name: task.to_string(),
            args: arguments.named,
            argv: arguments.rest,
            env,
            timeout: self.timeout,
        };
        script::eval_with_restored(source, &context, self.env.restored(self.defs.get(task)))
    }

    fn run_argv(&mut self, task: &str, argv: &[String], dir: &Path) -> Result<i32> {
        let (program, rest) = argv
            .split_first()
            .ok_or_else(|| Error::config(format!("task `{task}`: `argv` names no program")))?;
        let mut child = Command::new(program);
        child.args(rest).current_dir(dir);
        if let Some(def) = self.defs.get(task) {
            self.env
                .apply(&mut child, def, task, &self.base_path, &self.project_root);
        }
        if let Some(arguments) = self.arguments_for(task) {
            child.envs(arguments.env_vars());
        }
        run_command_to_completion(task, program, child, self.timeout)
    }
}

/// Spawn inside a killable process group and wait, honouring the timeout.
///
/// Shared with the Lua host API so an external command has identical cwd,
/// process-tree and timeout behaviour whether it came from `run`, an argv step,
/// or `run(...)` inside a Lua task.
pub(crate) fn run_command_to_completion(
    task: &str,
    program: &str,
    mut command: Command,
    timeout: Option<std::time::Duration>,
) -> Result<i32> {
    use crate::tasks::tree;

    let (mut child, mut handle) = tree::spawn_in_tree(&mut command)
        .map_err(|error| Error::other(format!("task `{task}`: cannot run `{program}`: {error}")))?;

    match tree::wait_with_timeout(&mut child, &mut handle, timeout) {
        // A signal-killed child reports no code; treat it as failure rather
        // than silently succeeding.
        Ok(Some(code)) => Ok(code),
        Ok(None) => Err(Error::other(format!(
            "task `{task}`: timed out after {}; the process tree was terminated",
            timeout
                .map(|limit| format!("{}s", limit.as_secs()))
                .unwrap_or_else(|| "the configured limit".into())
        ))),
        Err(error) => Err(Error::other(format!(
            "task `{task}`: waiting for `{program}` failed: {error}"
        ))),
    }
}

/// Whether leftover command-line arguments can be appended to a task.
///
/// Keyed on **how many command steps the task has**, not on whether `run` was
/// written as a string or a list. `run = "x"` and `run = ["x"]` are the same
/// task expressed two ways, so rewriting one into the other must not change
/// whether arguments are accepted -- that is the "upgrading a tier never
/// rewrites meaning" rule the whole layering rests on.
///
/// With several steps there is no defensible answer to "append where": the last
/// command? every command? what about a `{ tasks = [...] }` step? npm can append
/// because a script is always exactly one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendPolicy {
    /// Exactly one command step: leftover arguments go to it.
    Append,
    /// Anything else: leftover arguments are an error that says how to fix it.
    Refuse,
}

/// Quote one appended argument so `shell` reads it back as one word.
///
/// Joining with spaces turned `osdk run test -- "my file.txt"` into two
/// arguments; npm quotes what it appends for the same reason. `sh` and `pwsh`
/// quoting is exact. `cmd` has no exact quoting: double quotes protect spaces
/// and `& | < > ^ ( )`, but `%VAR%` still expands and an inner `"` cannot be
/// escaped -- the documented reason `argv` steps exist. Arguments made only of
/// characters no shell treats specially are left bare, so `--nocapture` stays
/// readable in `--dry-run`.
fn quote_for_shell(shell: &[String], arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+".contains(c));
    if plain {
        return arg.to_string();
    }
    let program = shell
        .first()
        .and_then(|program| Path::new(program).file_stem())
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match program.as_str() {
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "ash" => {
            format!("'{}'", arg.replace('\'', r"'\''"))
        }
        "pwsh" | "powershell" => format!("'{}'", arg.replace('\'', "''")),
        "cmd" if !arg.contains('"') => format!("\"{arg}\""),
        _ => arg.to_string(),
    }
}

/// Decide the append policy for a planned task.
pub fn append_policy(task: &PlannedTask) -> AppendPolicy {
    let mut commands = 0;
    let mut parallel = false;
    for step in &task.commands {
        match step {
            PlannedStep::Parallel { .. } => parallel = true,
            _ => commands += 1,
        }
    }
    if commands == 1 && !parallel {
        AppendPolicy::Append
    } else {
        AppendPolicy::Refuse
    }
}

/// A task the runner chose not to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub name: String,
}

/// Execute a plan, stopping at the first intolerable failure.
///
/// Independent task groups use forked execution contexts when supported by the
/// spawner, and wait for every worker before surfacing failure. Shared graphs
/// and ordering constraints keep deterministic serial execution.
pub fn execute(
    plan: &Plan,
    config_root: &Path,
    spawner: &mut dyn Spawner,
) -> Result<Vec<TaskOutcome>> {
    execute_with_freshness(plan, config_root, spawner, &mut None)
}

/// Run a task's teardown steps, returning the first non-zero exit code.
///
/// Called on both the success and failure paths, which is the point: teardown
/// that only ran on success would be useless for the case it exists to serve.
/// It is *not* called when the task never started or was skipped as fresh --
/// nothing was set up, so there is nothing to tear down.
fn run_post_steps(
    task: &PlannedTask,
    plan: &Plan,
    config_root: &Path,
    spawner: &mut dyn Spawner,
    outcome: &mut TaskOutcome,
    state: &mut Option<&mut crate::tasks::freshness::FreshnessState>,
    memo: &mut ExecutionMemo,
) -> Result<i32> {
    if task.post.is_empty() {
        return Ok(0);
    }
    let dir = resolve_dir(config_root, task.dir.as_deref());
    let mut first_failure = 0;

    for step in &task.post {
        spawner.set_timeout(task.timeout);
        let code = match step {
            PlannedStep::Command {
                shell,
                command,
                ignore_error,
            } => {
                let code = spawner.run(&task.name, shell, command, &dir)?;
                if code != 0 && *ignore_error {
                    outcome.tolerated_failures.push(command.clone());
                    continue;
                }
                code
            }
            PlannedStep::Argv { argv, ignore_error } => {
                let code = spawner.run_argv(&task.name, argv, &dir)?;
                if code != 0 && *ignore_error {
                    outcome.tolerated_failures.push(argv.join(" "));
                    continue;
                }
                code
            }
            #[cfg(feature = "scripts")]
            PlannedStep::Lua { source } => {
                let code = spawner.run_lua(&task.name, source, &dir)?;
                if code != 0 {
                    outcome.tolerated_failures.push("lua".into());
                }
                code
            }
            #[cfg(feature = "scripts")]
            PlannedStep::LuaFile { path } => {
                let code = spawner.run_lua_file(&task.name, path, &dir)?;
                if code != 0 {
                    outcome.tolerated_failures.push(path.display().to_string());
                }
                code
            }
            PlannedStep::Parallel { tasks } => {
                execute_group(tasks, plan, config_root, spawner, state, memo)?
            }
        };
        // Every teardown step gets its turn even after one fails: stopping
        // halfway would leave exactly the resources this is meant to release.
        if code != 0 && first_failure == 0 {
            first_failure = code;
        }
    }
    Ok(first_failure)
}

/// Resolve one task's steps against parsed argument values.
///
/// Done here rather than during planning so `--dry-run` and the real run share
/// one implementation; a second copy would drift and the preview would stop
/// matching what executes.
fn apply_arguments(
    task: &PlannedTask,
    values: &crate::tasks::args::Values,
    has_spec: bool,
) -> Result<Vec<PlannedStep>> {
    use crate::tasks::args;

    // A template that names `{{args}}` has already said where leftovers go.
    let consumes_rest = task.commands.iter().any(|step| match step {
        PlannedStep::Argv { argv, .. } => argv
            .iter()
            .any(|element| element.trim() == args::REST_PLACEHOLDER),
        _ => false,
    });

    let mut resolved = Vec::with_capacity(task.commands.len());
    for step in &task.commands {
        match step {
            PlannedStep::Argv { argv, ignore_error } => resolved.push(PlannedStep::Argv {
                argv: args::expand_argv(&task.name, argv, values)?,
                ignore_error: *ignore_error,
            }),
            other => resolved.push(other.clone()),
        }
    }

    if values.rest.is_empty() || consumes_rest {
        return Ok(resolved);
    }

    match append_policy(task) {
        AppendPolicy::Append => {
            for step in resolved.iter_mut() {
                match step {
                    // A script reads arguments from `osdk.args` / `osdk.argv`
                    // rather than having them appended to a command line.
                    #[cfg(feature = "scripts")]
                    PlannedStep::Lua { .. } | PlannedStep::LuaFile { .. } => continue,
                    // An argv step keeps each leftover as its own entry, so
                    // spaces and metacharacters survive intact.
                    PlannedStep::Argv { argv, .. } => {
                        argv.extend(values.rest.iter().cloned());
                        return Ok(resolved);
                    }
                    // A shell string can only be appended textually. On `sh`
                    // and `pwsh` that is quotable; on `cmd` it is not fully
                    // solvable, which is documented and is why `argv` exists.
                    PlannedStep::Command { command, shell, .. } => {
                        for arg in &values.rest {
                            command.push(' ');
                            command.push_str(&quote_for_shell(shell, arg));
                        }
                        return Ok(resolved);
                    }
                    PlannedStep::Parallel { .. } => continue,
                }
            }
            Ok(resolved)
        }
        AppendPolicy::Refuse => Err(Error::other(if has_spec {
            format!(
                "task `{name}` got {count} argument(s) its declaration does not cover; \
                 add `{{{{args}}}}` to an argv step to receive them",
                name = task.name,
                count = values.rest.len()
            )
        } else {
            format!(
                "task `{name}` does not accept arguments: it has several steps, so there is no \
                 single place to append them. Add `{{{{args}}}}` to an argv step, or declare \
                 them with [[tasks.{name}.args]]",
                name = task.name
            )
        })),
    }
}

/// Execute a plan, consulting and updating freshness state when one is given.
///
/// Freshness is applied per task rather than to the plan as a whole: a fresh
/// dependency is skipped while its dependent still runs, which is the behaviour
/// make has and the reason `sources` is useful at all.
pub fn execute_with_freshness(
    plan: &Plan,
    config_root: &Path,
    spawner: &mut dyn Spawner,
    state: &mut Option<&mut crate::tasks::freshness::FreshnessState>,
) -> Result<Vec<TaskOutcome>> {
    let values = crate::tasks::args::Values::default();
    execute_full(plan, config_root, spawner, state, &values, false)
}

/// A copy of `plan` with argument substitution already applied.
///
/// Exists so `--dry-run` renders the same strings `execute_full` would run,
/// using the same `apply_arguments`. Rendering the raw template instead would
/// make the preview quietly disagree with reality, which defeats the point of
/// previewing.
pub fn resolve_for_preview(
    plan: &Plan,
    values: &crate::tasks::args::Values,
    has_spec: bool,
) -> Result<Plan> {
    let mut previewed = plan.clone();
    for task in &mut previewed.steps {
        if task.name == previewed.root {
            task.commands = apply_arguments(task, values, has_spec)?;
        }
    }
    Ok(previewed)
}

/// Execute a plan with argument values and freshness state.
pub fn execute_full(
    plan: &Plan,
    config_root: &Path,
    spawner: &mut dyn Spawner,
    state: &mut Option<&mut crate::tasks::freshness::FreshnessState>,
    values: &crate::tasks::args::Values,
    has_spec: bool,
) -> Result<Vec<TaskOutcome>> {
    execute_full_inner(
        plan,
        config_root,
        spawner,
        state,
        values,
        has_spec,
        &mut ExecutionMemo {
            ordered_groups: std::sync::Arc::new(group_orders(plan)),
            ..ExecutionMemo::default()
        },
    )
}

type GroupOrders = BTreeMap<Vec<String>, Vec<String>>;

fn task_groups(task: &PlannedTask) -> impl Iterator<Item = &Vec<String>> {
    task.commands
        .iter()
        .chain(&task.post)
        .filter_map(|step| match step {
            PlannedStep::Parallel { tasks } => Some(tasks),
            _ => None,
        })
}

/// Plan is publicly constructible. Recover only the ordering fields not
/// stored separately on PlannedTask, once per execution with grouped waits.
/// Commands and prerequisite names are already resolved for this platform.
fn group_orders(plan: &Plan) -> GroupOrders {
    let mut ordered = BTreeMap::new();
    if !plan.steps.iter().any(|task| task.has_ordering_constraint) {
        return ordered;
    }
    let groups: std::collections::BTreeSet<_> = plan.steps.iter().flat_map(task_groups).collect();
    if groups.is_empty() {
        return ordered;
    }

    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Hints {
        alias: Vec<String>,
        active_alias: Option<Vec<String>>,
        wait_for: Vec<String>,
        resolved_wait_for: Option<Vec<String>>,
    }
    let mut set = TaskSet::default();
    let mut complete = true;
    for task in &plan.steps {
        let Ok(hints) = toml::from_str::<Hints>(&task.definition) else {
            complete = false;
            break;
        };
        if task.definition.is_empty() || (task.has_ordering_constraint && hints.wait_for.is_empty())
        {
            complete = false;
            break;
        }
        for alias in hints.active_alias.unwrap_or(hints.alias) {
            set.aliases.insert(alias, task.name.clone());
        }
        let nested = task_groups(task)
            .map(|tasks| RunStep::Parallel {
                tasks: tasks.clone(),
            })
            .collect();
        set.tasks.insert(
            task.name.clone(),
            TaskDef {
                depends: task.prerequisites.clone(),
                wait_for: hints.resolved_wait_for.unwrap_or(hints.wait_for),
                run: Some(super::RunSpec::Many(nested)),
                ..TaskDef::default()
            },
        );
    }

    let by_name: BTreeMap<_, _> = plan.steps.iter().map(|task| (&task.name, task)).collect();
    for members in groups {
        let mut seen = std::collections::BTreeSet::new();
        let mut scope = Vec::new();
        for member in members {
            let dependencies = by_name
                .get(member)
                .into_iter()
                .flat_map(|task| &task.prerequisites);
            for name in dependencies.chain(std::iter::once(member)) {
                if seen.insert(name) {
                    scope.push(name.clone());
                }
            }
        }
        if !complete {
            // A hand-built plan may have no definition. Keep the supplied
            // serial order rather than treating its hints as absent.
            scope.sort_by_key(|name| plan.steps.iter().position(|task| &task.name == name));
        } else if !set.order_branches(&mut scope) {
            continue;
        }
        ordered.insert(members.clone(), scope);
    }
    ordered
}

#[derive(Clone, Default)]
struct ExecutionMemo {
    ordered_groups: std::sync::Arc<GroupOrders>,
    completed: BTreeMap<String, i32>,
    running: std::collections::BTreeSet<String>,
}

// Resolve prerequisites once before launching independent branches. Overlapping
// nested task graphs stay serial so a task cannot be executed by two workers.
fn execute_group(
    tasks: &[String],
    plan: &Plan,
    root: &Path,
    spawner: &mut dyn Spawner,
    state: &mut Option<&mut crate::tasks::freshness::FreshnessState>,
    memo: &mut ExecutionMemo,
) -> Result<i32> {
    let orders = std::sync::Arc::clone(&memo.ordered_groups);
    if let Some(ordered) = orders.get(tasks) {
        let mut first = 0;
        for name in ordered {
            let code = execute_group_task(name, plan, root, spawner, state, memo)?;
            if first == 0 {
                first = code;
            }
        }
        return Ok(first);
    }
    for name in tasks {
        let task = plan
            .steps
            .iter()
            .find(|task| &task.name == name)
            .ok_or_else(|| Error::config(format!("unknown grouped task `{name}`")))?;
        for dependency in &task.prerequisites {
            execute_group_task(dependency, plan, root, spawner, state, memo)?;
        }
    }
    fn reachable(
        name: &str,
        plan: &Plan,
        memo: &ExecutionMemo,
        names: &mut std::collections::BTreeSet<String>,
    ) {
        if memo.completed.contains_key(name) || !names.insert(name.to_string()) {
            return;
        }
        if let Some(task) = plan.steps.iter().find(|task| task.name == name) {
            for dependency in &task.prerequisites {
                reachable(dependency, plan, memo, names);
            }
            for step in task.commands.iter().chain(&task.post) {
                if let PlannedStep::Parallel { tasks } = step {
                    for child in tasks {
                        reachable(child, plan, memo, names);
                    }
                }
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut branches = Vec::new();
    let mut independent = tasks.len() > 1;
    for name in tasks {
        let mut names = std::collections::BTreeSet::new();
        reachable(name, plan, memo, &mut names);
        if !seen.is_disjoint(&names) {
            independent = false;
        }
        seen.extend(names.iter().cloned());
        branches.push(names);
    }
    let forks: Option<Vec<_>> = if independent {
        tasks.iter().map(|_| spawner.fork()).collect()
    } else {
        None
    };
    let Some(forks) = forks else {
        let mut first = 0;
        for name in tasks {
            let code = execute_group_task(name, plan, root, spawner, state, memo)?;
            if first == 0 && code != 0 {
                first = code;
            }
        }
        return Ok(first);
    };
    let mut first = 0;
    let mut first_error = None;
    let mut jobs = tasks.iter().zip(branches).zip(forks);
    loop {
        let batch: Vec<_> = jobs.by_ref().take(8).collect();
        if batch.is_empty() {
            break;
        }
        let results = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .into_iter()
                .map(|((name, names), mut fork)| {
                    let mut local_memo = memo.clone();
                    let mut local_state = state.as_deref().cloned();
                    scope.spawn(move || {
                        let result = execute_group_task(
                            name,
                            plan,
                            root,
                            fork.as_mut(),
                            &mut local_state.as_mut(),
                            &mut local_memo,
                        );
                        (result, names, local_memo, local_state)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join())
                .collect::<Vec<_>>()
        });
        for result in results {
            let (result, names, local_memo, local_state) =
                result.map_err(|_| Error::other("task worker panicked"))?;
            for name in names {
                if let Some(code) = local_memo.completed.get(&name) {
                    memo.completed.insert(name.clone(), *code);
                }
                if let (Some(target), Some(source)) = (state.as_deref_mut(), local_state.as_ref()) {
                    if let Some(record) = source.tasks.get(&name) {
                        target.tasks.insert(name, record.clone());
                    }
                }
            }
            match result {
                Ok(code) if first == 0 => first = code,
                Err(error) if first_error.is_none() => first_error = Some(error),
                _ => {}
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(first),
    }
}

fn execute_group_task(
    name: &str,
    plan: &Plan,
    config_root: &Path,
    spawner: &mut dyn Spawner,
    state: &mut Option<&mut crate::tasks::freshness::FreshnessState>,
    memo: &mut ExecutionMemo,
) -> Result<i32> {
    if let Some(code) = memo.completed.get(name) {
        return Ok(*code);
    }
    let target = plan
        .steps
        .iter()
        .find(|task| task.name == name)
        .ok_or_else(|| {
            Error::config(format!("task `{name}` is missing from its execution plan"))
        })?;
    let mut subplan = plan.clone();
    subplan.root = name.to_owned();
    for task in &mut subplan.steps {
        task.standalone = false;
    }
    let mut selected = Vec::new();
    for name in target
        .prerequisites
        .iter()
        .chain(std::iter::once(&target.name))
    {
        let mut task = plan
            .steps
            .iter()
            .find(|task| &task.name == name)
            .ok_or_else(|| {
                Error::config(format!("task `{name}` is missing from its execution plan"))
            })?
            .clone();
        task.standalone = true;
        selected.push(task);
    }
    subplan
        .steps
        .retain(|task| !selected.iter().any(|item| item.name == task.name));
    selected.extend(subplan.steps);
    subplan.steps = selected;
    let outcomes = execute_full_inner(
        &subplan,
        config_root,
        spawner,
        state,
        &crate::tasks::args::Values::default(),
        false,
        memo,
    )?;
    Ok(outcomes
        .iter()
        .find(|outcome| outcome.code != 0)
        .map_or(0, |outcome| outcome.code))
}

fn execute_full_inner(
    plan: &Plan,
    config_root: &Path,
    spawner: &mut dyn Spawner,
    state: &mut Option<&mut crate::tasks::freshness::FreshnessState>,
    values: &crate::tasks::args::Values,
    has_spec: bool,
    memo: &mut ExecutionMemo,
) -> Result<Vec<TaskOutcome>> {
    use crate::tasks::freshness;

    let mut outcomes = Vec::new();
    for task in &plan.steps {
        // Present only so a parallel step can find its commands; running it here
        // as well would execute it twice.
        if !task.standalone || memo.completed.get(&task.name) == Some(&0) {
            continue;
        }

        // Each consumer sees a shared failure. A cached result must never
        // leave the failed prerequisite marked as running for the next one.
        if let Some(code) = memo.completed.get(&task.name).copied() {
            return Ok(vec![TaskOutcome {
                name: task.name.clone(),
                code,
                tolerated_failures: Vec::new(),
                skipped: false,
            }]);
        }
        if !memo.running.insert(task.name.clone()) {
            return Err(Error::config(format!(
                "task reference cycle at `{}`",
                task.name
            )));
        }
        let inputs = plan.freshness_inputs(task, config_root, values);
        if let Some(state) = state.as_deref() {
            if !freshness::decide(&inputs, state)?.should_run() {
                memo.completed.insert(task.name.clone(), 0);
                memo.running.remove(&task.name);
                outcomes.push(TaskOutcome {
                    name: task.name.clone(),
                    code: 0,
                    tolerated_failures: Vec::new(),
                    skipped: true,
                });
                continue;
            }
        }

        spawner.set_timeout(task.timeout);
        let dir = resolve_dir(config_root, task.dir.as_deref());
        let steps = if let Some(values) = inputs.arguments {
            apply_arguments(task, values, has_spec)?
        } else {
            task.commands.clone()
        };
        let mut outcome = TaskOutcome {
            name: task.name.clone(),
            code: 0,
            tolerated_failures: Vec::new(),
            skipped: false,
        };
        for step in &steps {
            spawner.set_timeout(task.timeout);
            match step {
                #[cfg(feature = "scripts")]
                PlannedStep::Lua { source } => {
                    let code = match spawner.run_lua(&task.name, source, &dir) {
                        Ok(code) => code,
                        Err(error) => {
                            let _ = run_post_steps(
                                task,
                                plan,
                                config_root,
                                spawner,
                                &mut outcome,
                                state,
                                memo,
                            );
                            return Err(error);
                        }
                    };
                    if code != 0 {
                        run_post_steps(
                            task,
                            plan,
                            config_root,
                            spawner,
                            &mut outcome,
                            state,
                            memo,
                        )?;
                        outcome.code = code;
                        memo.completed.insert(task.name.clone(), outcome.code);
                        memo.running.remove(&task.name);
                        outcomes.push(outcome);
                        return Ok(outcomes);
                    }
                }
                #[cfg(feature = "scripts")]
                PlannedStep::LuaFile { path } => {
                    let code = match spawner.run_lua_file(&task.name, path, &dir) {
                        Ok(code) => code,
                        Err(error) => {
                            let _ = run_post_steps(
                                task,
                                plan,
                                config_root,
                                spawner,
                                &mut outcome,
                                state,
                                memo,
                            );
                            return Err(error);
                        }
                    };
                    if code != 0 {
                        run_post_steps(
                            task,
                            plan,
                            config_root,
                            spawner,
                            &mut outcome,
                            state,
                            memo,
                        )?;
                        outcome.code = code;
                        memo.completed.insert(task.name.clone(), outcome.code);
                        memo.running.remove(&task.name);
                        outcomes.push(outcome);
                        return Ok(outcomes);
                    }
                }
                PlannedStep::Argv { argv, ignore_error } => {
                    let code = match spawner.run_argv(&task.name, argv, &dir) {
                        Ok(code) => code,
                        Err(error) => {
                            let _ = run_post_steps(
                                task,
                                plan,
                                config_root,
                                spawner,
                                &mut outcome,
                                state,
                                memo,
                            );
                            return Err(error);
                        }
                    };
                    if code != 0 {
                        if *ignore_error {
                            outcome.tolerated_failures.push(argv.join(" "));
                            continue;
                        }
                        // The task body failed, but it *did* start, so teardown
                        // owes its work -- that is the whole reason `run_post`
                        // exists rather than a last line of `run`.
                        run_post_steps(
                            task,
                            plan,
                            config_root,
                            spawner,
                            &mut outcome,
                            state,
                            memo,
                        )?;
                        outcome.code = code;
                        memo.completed.insert(task.name.clone(), outcome.code);
                        memo.running.remove(&task.name);
                        outcomes.push(outcome);
                        return Ok(outcomes);
                    }
                }
                PlannedStep::Command {
                    shell,
                    command,
                    ignore_error,
                } => {
                    let code = match spawner.run(&task.name, shell, command, &dir) {
                        Ok(code) => code,
                        // A timeout arrives as an error, and the task did start
                        // -- so teardown is owed exactly as much as after an
                        // ordinary failure. Propagating straight out would skip
                        // the cleanup precisely when the runaway left the most
                        // behind.
                        Err(error) => {
                            let _ = run_post_steps(
                                task,
                                plan,
                                config_root,
                                spawner,
                                &mut outcome,
                                state,
                                memo,
                            );
                            return Err(error);
                        }
                    };
                    if code != 0 {
                        if *ignore_error {
                            outcome.tolerated_failures.push(command.clone());
                            continue;
                        }
                        run_post_steps(
                            task,
                            plan,
                            config_root,
                            spawner,
                            &mut outcome,
                            state,
                            memo,
                        )?;
                        outcome.code = code;
                        memo.completed.insert(task.name.clone(), outcome.code);
                        memo.running.remove(&task.name);
                        outcomes.push(outcome);
                        return Ok(outcomes);
                    }
                }
                PlannedStep::Parallel { tasks } => {
                    let first_failure =
                        match execute_group(tasks, plan, config_root, spawner, state, memo) {
                            Ok(code) => code,
                            Err(error) => {
                                let _ = run_post_steps(
                                    task,
                                    plan,
                                    config_root,
                                    spawner,
                                    &mut outcome,
                                    state,
                                    memo,
                                );
                                return Err(error);
                            }
                        };
                    if first_failure != 0 {
                        run_post_steps(
                            task,
                            plan,
                            config_root,
                            spawner,
                            &mut outcome,
                            state,
                            memo,
                        )?;
                        outcome.code = first_failure;
                        memo.completed.insert(task.name.clone(), outcome.code);
                        memo.running.remove(&task.name);
                        outcomes.push(outcome);
                        return Ok(outcomes);
                    }
                }
            }
        }
        // The body succeeded; teardown still runs, and its failure becomes the
        // task's failure -- a clean test run whose cleanup broke has not left
        // the machine in the state it promised.
        let post_code =
            run_post_steps(task, plan, config_root, spawner, &mut outcome, state, memo)?;
        if post_code != 0 {
            outcome.code = post_code;
            memo.completed.insert(task.name.clone(), outcome.code);
            memo.running.remove(&task.name);
            outcomes.push(outcome);
            return Ok(outcomes);
        }

        // Only a clean run updates the record: storing state after a failure
        // would let the next invocation skip a task that never succeeded.
        if outcome.code == 0 {
            if let Some(state) = state.as_deref_mut() {
                freshness::record(&inputs, state)?;
            }
        }
        memo.completed.insert(task.name.clone(), outcome.code);
        memo.running.remove(&task.name);
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::TaskEntry;

    #[test]
    fn appended_arguments_stay_one_word_in_each_shell() {
        let shell = |spec: &str| spec.split(' ').map(String::from).collect::<Vec<_>>();
        let sh = shell("sh -c");
        assert_eq!(quote_for_shell(&sh, "--nocapture"), "--nocapture");
        assert_eq!(quote_for_shell(&sh, "my file.txt"), "'my file.txt'");
        assert_eq!(quote_for_shell(&sh, "it's"), r"'it'\''s'");
        assert_eq!(quote_for_shell(&sh, ""), "''");
        let pwsh = shell("pwsh -Command");
        assert_eq!(quote_for_shell(&pwsh, "it's $x"), "'it''s $x'");
        let cmd = shell("cmd /c");
        assert_eq!(quote_for_shell(&cmd, "a & b"), "\"a & b\"");
        // An inner quote has no cmd escape; it is passed through untouched.
        assert_eq!(quote_for_shell(&cmd, "a\"b"), "a\"b");
    }

    #[test]
    fn an_appended_argument_with_a_space_reaches_the_shell_as_one_word() {
        let shell = default_shell();
        // Counts its arguments, so a split word shows up as 2.
        let script = if cfg!(windows) {
            format!(
                "for %a in ({}) do @echo [%~a]",
                quote_for_shell(&shell, "y z")
            )
        } else {
            format!("set -- {}; echo \"[$#]\"", quote_for_shell(&shell, "y z"))
        };
        let output = shell_command(&shell, &script).unwrap().output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let expected = if cfg!(windows) { "[y z]" } else { "[1]" };
        assert_eq!(stdout.trim_end(), expected);
    }

    #[test]
    fn shell_steps_reach_the_default_shell_exactly_as_written() {
        // Quotes inside a step are the shell's to interpret. cmd.exe used to
        // receive them backslash-escaped and print `\"a b\"`.
        let output = shell_command(&default_shell(), r#"echo "a b" 'c'"#)
            .unwrap()
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let expected = if cfg!(windows) {
            r#""a b" 'c'"#
        } else {
            "a b c"
        };
        assert_eq!(stdout.trim_end(), expected);
    }

    fn set_from(toml: &str) -> TaskSet {
        let entries: BTreeMap<String, TaskEntry> = toml::from_str(toml).expect("parse");
        let mut set = TaskSet::default();
        set.apply(entries).expect("apply");
        set
    }

    fn commands_of(plan: &Plan, name: &str) -> Vec<String> {
        plan.steps
            .iter()
            .find(|task| task.name == name)
            .expect("task in plan")
            .commands
            .iter()
            .filter_map(|step| match step {
                PlannedStep::Command { command, .. } => Some(command.clone()),
                PlannedStep::Argv { argv, .. } => Some(argv.join(" ")),
                #[cfg(feature = "scripts")]
                PlannedStep::Lua { .. } | PlannedStep::LuaFile { .. } => None,
                PlannedStep::Parallel { .. } => None,
            })
            .collect()
    }

    /// Records what would have run, so execution semantics can be asserted
    /// without spawning a single process.
    #[derive(Default)]
    struct RecordingSpawner {
        ran: Vec<String>,
        /// Commands that should report failure, and with what code.
        fail: BTreeMap<String, i32>,
        /// Commands that should fail as an `Err`, the way a timeout does.
        error_on: BTreeMap<String, String>,
    }

    impl Spawner for RecordingSpawner {
        fn run(
            &mut self,
            _task: &str,
            _shell: &[String],
            command: &str,
            _dir: &Path,
        ) -> Result<i32> {
            self.ran.push(command.to_string());
            if let Some(message) = self.error_on.get(command) {
                return Err(Error::other(message.clone()));
            }
            Ok(self.fail.get(command).copied().unwrap_or(0))
        }

        /// Records argv entries joined by a unit separator, so a test can tell
        /// `["a b"]` (one argument containing a space) from `["a", "b"]` (two).
        /// Joining with a space would erase exactly the distinction that makes
        /// argv steps injection-proof.
        fn run_argv(&mut self, _task: &str, argv: &[String], _dir: &Path) -> Result<i32> {
            let recorded = argv.join("\u{1f}");
            self.ran.push(recorded.clone());
            Ok(self.fail.get(&recorded).copied().unwrap_or(0))
        }
    }

    fn write_file(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, contents).unwrap();
    }

    #[test]
    fn grouped_tasks_run_shared_dependencies_once_and_keep_nested_lifecycle() {
        let set = set_from(
            r#"
prepare = "prepare"
nested = "nested"
[left]
depends = ["prepare"]
run = "left"
run_post = "left-post"
[right]
depends = ["prepare"]
run = ["right", { tasks = ["nested"] }]
[all]
run = [{ tasks = ["left", "right"] }]
"#,
        );
        let built = plan(&set, "all").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            ["prepare", "left", "left-post", "right", "nested"]
        );
    }

    #[test]
    fn grouped_tasks_honor_wait_for_between_members_and_their_prerequisites() {
        for members in [
            r#""build", "format""#,
            r#""format", "build""#,
            r#""pipeline""#,
        ] {
            let set = set_from(
                &r#"
generate = { run = "generate", wait_for = ["format"] }
format = "format"
build = { run = "build", depends = ["generate"] }
pipeline = { run = "pipeline", depends = ["build", "format"] }
all = { run = [{ tasks = [MEMBERS] }, "after"] }
"#
                .replace("MEMBERS", members),
            );
            let built = plan(&set, "all").unwrap();
            let mut spawner = RecordingSpawner::default();
            execute(&built, Path::new("."), &mut spawner).unwrap();
            let mut expected = vec!["format", "generate", "build"];
            if members == r#""pipeline""# {
                expected.push("pipeline");
            }
            expected.push("after");
            assert_eq!(spawner.ran, expected, "{members}");
        }
    }

    #[test]
    fn wait_for_uses_the_active_alias_even_when_the_previous_owner_is_planned_last() {
        let set = set_from(
            r#"
a = { run = "a", alias = ["fmt"] }
z = { run = "z", alias = ["fmt"], wait_for = ["a"] }
waiter = { run = "waiter", wait_for = ["fmt"] }
direct = { run = "done", depends = ["waiter", "z", "a"] }
group = { run = [{ tasks = ["waiter", "z", "a"] }, "done"] }
unselected = { run = [{ tasks = ["waiter", "a"] }, "done"] }
"#,
        );
        assert_eq!(set.resolve("fmt"), Some("z"));
        let run = |root| {
            let built = plan(&set, root).unwrap();
            let mut spawner = RecordingSpawner::default();
            execute(&built, Path::new("."), &mut spawner).unwrap();
            spawner.ran
        };
        assert_eq!(run("direct"), ["a", "z", "waiter", "done"]);
        assert_eq!(run("group"), ["a", "z", "waiter", "done"]);
        assert_eq!(run("unselected"), ["waiter", "a", "done"]);
    }

    #[test]
    fn wait_for_does_not_revive_a_shadowed_alias_when_a_real_task_takes_its_name() {
        let mut set = set_from(
            r#"
a = { run = "a", alias = ["fmt", "other"] }
z = { run = "z", alias = ["fmt"] }
"#,
        );
        set.apply(
            toml::from_str(
                r#"
z = "z"
fmt = "fmt"
waiter = { run = "waiter", wait_for = ["fmt", "missing"] }
group = { run = [{ tasks = ["waiter", "a"] }] }
included = { run = [{ tasks = ["waiter", "fmt", "a"] }] }
"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(set.resolve("fmt"), Some("fmt"));
        assert_eq!(set.resolve("other"), Some("a"));
        let run = |set: &TaskSet, name| {
            let mut spawner = RecordingSpawner::default();
            execute(&plan(set, name).unwrap(), Path::new("."), &mut spawner).unwrap();
            spawner.ran
        };
        assert_eq!(run(&set, "group"), ["waiter", "a"]);
        assert_eq!(run(&set, "included"), ["fmt", "waiter", "a"]);
        set.tasks.get_mut("waiter").unwrap().wait_for = vec!["fmt".into()];
        assert_eq!(run(&set, "group"), ["waiter", "a"]);
        set.tasks.get_mut("waiter").unwrap().wait_for = vec!["other".into()];
        assert_eq!(run(&set, "group"), ["a", "waiter"]);
    }

    #[test]
    fn wait_for_alias_and_resolved_target_both_affect_freshness() {
        let temp = tempfile::tempdir().unwrap();
        write_file(temp.path(), "input", "stable");
        let mut state = crate::tasks::freshness::FreshnessState::default();
        let mut set = set_from(
            r#"
a = { run = "a", alias = ["fmt"] }
z = "z"
waiter = { run = "waiter", wait_for = ["fmt"], sources = ["input"], freshness = "hash" }
"#,
        );
        let mut skipped = |set: &TaskSet| {
            let built = plan(set, "waiter").unwrap();
            let mut spawner = RecordingSpawner::default();
            execute_with_freshness(&built, temp.path(), &mut spawner, &mut Some(&mut state))
                .unwrap()[0]
                .skipped
        };
        assert!(!skipped(&set));
        assert!(skipped(&set));
        set.apply(toml::from_str(r#"z = { run = "z", alias = ["fmt"] }"#).unwrap())
            .unwrap();
        assert!(!skipped(&set), "alias now resolves to a different task");
        assert!(skipped(&set));
        set.tasks.get_mut("waiter").unwrap().wait_for = vec!["z".into()];
        assert!(!skipped(&set), "the written definition changed");
    }

    #[test]
    fn wait_for_orders_the_branch_that_would_first_run_a_shared_child() {
        let set = set_from(
            r#"
prepare = { run = "prepare", wait_for = ["fmt"] }
format = { run = "format", alias = ["fmt"] }
build = { run = "build", depends = ["fmt", "prepare"] }
wrapper = { run = ["start", { tasks = ["prepare"] }, "finish"] }
outer = { run = [{ tasks = ["wrapper", "build"] }, "outer"] }
"#,
        );
        let built = plan(&set, "outer").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            ["format", "start", "prepare", "finish", "build", "outer"]
        );
    }

    #[test]
    fn wait_for_prefers_a_scheduled_target_even_if_the_waiter_also_calls_it() {
        let set = set_from(
            r#"
format = { run = "format", alias = ["fmt"] }
wrapper = { wait_for = ["fmt"], run = ["wrapper", { tasks = ["format"] }] }
direct = { run = "done", depends = ["wrapper", "format"] }
group = { run = [{ tasks = ["wrapper", "format"] }, "done"] }
"#,
        );
        for root in ["direct", "group"] {
            let built = plan(&set, root).unwrap();
            let mut spawner = RecordingSpawner::default();
            execute(&built, Path::new("."), &mut spawner).unwrap();
            assert_eq!(spawner.ran, ["format", "wrapper", "done"], "{root}");
        }
    }

    #[test]
    fn wait_for_can_use_a_shared_target_from_an_independent_branch() {
        let set = set_from(
            r#"
format = "format"
waiter = { run = "waiter", wait_for = ["format"] }
late = { run = [{ tasks = ["format"] }, "late"], depends = ["waiter"] }
early = { run = [{ tasks = ["format"] }, "early"] }
all = { run = "done", depends = ["waiter", "late", "early"] }
"#,
        );
        let built = plan(&set, "all").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, ["format", "early", "waiter", "late", "done"]);
    }

    #[test]
    fn wait_for_keeps_nested_bodies_and_teardown_in_their_own_branches() {
        let set = set_from(
            r#"
prepare = { run = "prepare", wait_for = ["fmt"] }
format = { run = "format", alias = ["fmt"] }
build = { run = "build", depends = ["prepare"] }
left = { run = ["start-left", { tasks = ["build"] }, "end-left"] }
right = { run = "start-right", run_post = [{ tasks = ["format"] }, "end-right"] }
group = { run = [{ tasks = ["left", "right"] }, "done"] }
direct = { run = "done", depends = ["left", "right"] }
"#,
        );
        for root in ["direct", "group"] {
            let built = plan(&set, root).unwrap();
            let mut spawner = RecordingSpawner::default();
            execute(&built, Path::new("."), &mut spawner).unwrap();
            assert_eq!(
                spawner.ran,
                [
                    "start-right",
                    "format",
                    "end-right",
                    "start-left",
                    "prepare",
                    "build",
                    "end-left",
                    "done"
                ],
                "{root}"
            );
        }
        let mut preview = set.execution_order("direct").unwrap();
        set.apply_wait_for(&mut preview);
        assert_eq!(preview, ["right", "left", "direct"]);
    }

    #[test]
    fn grouped_tasks_skip_all_consumers_of_a_failed_waiting_prerequisite() {
        let set = set_from(
            r#"
generate = { run = "generate", wait_for = ["format"], run_post = "cleanup" }
format = "format"
build = { run = "build", depends = ["generate"], run_post = "build-post" }
test = { run = "test", depends = ["generate"] }
audit = "audit"
all = { run = [{ tasks = ["build", "test", "format", "audit"] }, "after"], run_post = "all-post" }
"#,
        );
        let built = plan(&set, "all").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("generate".into(), 23);
        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            ["format", "generate", "cleanup", "audit", "all-post"]
        );
        assert_eq!(outcomes.last().unwrap().code, 23);
    }

    /// Separator the RecordingSpawner joins argv entries with, so tests can
    /// assert on argument *boundaries* rather than on a flattened string.
    const SEP: &str = "\u{1f}";

    fn values_from(spec_toml: &str, input: &[&str]) -> crate::tasks::args::Values {
        let spec: crate::tasks::args::Spec = toml::from_str(spec_toml).expect("spec");
        let input: Vec<String> = input.iter().map(|value| value.to_string()).collect();
        crate::tasks::args::parse("t", &spec, &input).expect("parse")
    }

    /// The central safety property: a value full of shell metacharacters stays
    /// exactly one argument.
    ///
    /// This is why substitution is confined to argv steps. On `cmd` there is no
    /// quoting that survives `%VAR%` expansion, so interpolating into a shell
    /// string could not offer this guarantee -- and a guarantee that holds on
    /// two platforms out of three is worse than none, because it gets trusted.
    #[test]
    fn a_substituted_value_cannot_break_out_into_extra_arguments() {
        let set = set_from(
            r#"
[deploy]
run = [{ argv = ["echo", "{{msg}}"] }]

[[deploy.args]]
name = "msg"
"#,
        );
        let built = plan(&set, "deploy").unwrap();
        let nasty = r#"prod & del /f /s /q C:\ | echo "pwned" %PATH% $(id) `id`"#;
        let values = values_from("[[args]]\nname = \"msg\"\n", &[nasty]);

        let mut spawner = RecordingSpawner::default();
        execute_full(
            &built,
            Path::new("."),
            &mut spawner,
            &mut None,
            &values,
            true,
        )
        .unwrap();

        let parts: Vec<&str> = spawner.ran[0].split(SEP).collect();
        assert_eq!(
            parts.len(),
            2,
            "value split into extra arguments: {parts:?}"
        );
        assert_eq!(parts[0], "echo");
        assert_eq!(parts[1], nasty, "value must arrive verbatim");
    }

    /// `{{args}}` must produce one argv entry per argument.
    #[test]
    fn rest_arguments_stay_separate_entries() {
        let set = set_from(
            r#"
[test]
run = [{ argv = ["cargo", "test", "{{args}}"] }]
"#,
        );
        let built = plan(&set, "test").unwrap();
        let values = values_from("", &["--nocapture", "one two"]);

        let mut spawner = RecordingSpawner::default();
        execute_full(
            &built,
            Path::new("."),
            &mut spawner,
            &mut None,
            &values,
            false,
        )
        .unwrap();

        let parts: Vec<&str> = spawner.ran[0].split(SEP).collect();
        assert_eq!(parts, vec!["cargo", "test", "--nocapture", "one two"]);
    }

    /// Both spellings of a single command accept appended arguments, because
    /// the policy keys on step count -- rewriting `"x"` as `["x"]` must not
    /// silently change whether arguments are taken.
    #[test]
    fn a_single_command_accepts_appended_arguments_in_either_spelling() {
        for source in [r#"t = "cargo test""#, r#"t = ["cargo test"]"#] {
            let set = set_from(source);
            let built = plan(&set, "t").unwrap();
            assert_eq!(
                append_policy(&built.steps[0]),
                AppendPolicy::Append,
                "spelling changed the policy: {source}"
            );

            let values = values_from("", &["--nocapture"]);
            let mut spawner = RecordingSpawner::default();
            execute_full(
                &built,
                Path::new("."),
                &mut spawner,
                &mut None,
                &values,
                false,
            )
            .unwrap();
            assert_eq!(spawner.ran, vec!["cargo test --nocapture"], "{source}");
        }
    }

    /// Several steps refuse, and the error says how to fix it.
    #[test]
    fn a_multi_step_task_refuses_arguments_with_an_actionable_message() {
        let set = set_from(
            r#"
[ci]
run = ["fmt", "test"]
"#,
        );
        let built = plan(&set, "ci").unwrap();
        assert_eq!(append_policy(&built.steps[0]), AppendPolicy::Refuse);

        let values = values_from("", &["--nocapture"]);
        let mut spawner = RecordingSpawner::default();
        let error = execute_full(
            &built,
            Path::new("."),
            &mut spawner,
            &mut None,
            &values,
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("does not accept arguments"), "{error}");
        assert!(
            error.contains("{{args}}"),
            "message must show the fix: {error}"
        );
        assert!(spawner.ran.is_empty(), "nothing may run before the refusal");
    }

    /// A parallel step also removes the single obvious place to append.
    #[test]
    fn a_task_with_a_parallel_step_refuses_arguments() {
        let set = set_from(
            r#"
a = "run-a"

[all]
run = [{ tasks = ["a"] }]
"#,
        );
        let built = plan(&set, "all").unwrap();
        let all = built.steps.iter().find(|s| s.name == "all").unwrap();
        assert_eq!(append_policy(all), AppendPolicy::Refuse);
    }

    /// Arguments belong to the named task, not to what it depends on.
    #[test]
    fn appended_arguments_do_not_leak_into_dependencies() {
        let set = set_from(
            r#"
prep = "do-prep"

[build]
run = "do-build"
depends = ["prep"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let values = values_from("", &["--flag"]);

        let mut spawner = RecordingSpawner::default();
        execute_full(
            &built,
            Path::new("."),
            &mut spawner,
            &mut None,
            &values,
            false,
        )
        .unwrap();
        assert_eq!(spawner.ran, vec!["do-prep", "do-build --flag"]);
    }

    #[test]
    fn plan_keeps_tool_requirements_on_each_scheduled_task() {
        let set = set_from(
            r#"
[prep]
run = "do-prep"
tools = ["python"]

[build]
run = "do-build"
depends = ["prep"]
tools = ["rust", "cargo:cargo-nextest"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        assert_eq!(built.steps[0].name, "prep");
        assert_eq!(built.steps[0].tools, ["python"]);
        assert_eq!(built.steps[1].name, "build");
        assert_eq!(built.steps[1].tools, ["rust", "cargo:cargo-nextest"]);
    }

    /// A template naming `{{args}}` consumes the leftovers, so nothing is
    /// appended a second time.
    #[test]
    fn an_explicit_rest_placeholder_suppresses_appending() {
        let set = set_from(
            r#"
[t]
run = [{ argv = ["prog", "{{args}}", "--tail"] }]
"#,
        );
        let built = plan(&set, "t").unwrap();
        let values = values_from("", &["x"]);

        let mut spawner = RecordingSpawner::default();
        execute_full(
            &built,
            Path::new("."),
            &mut spawner,
            &mut None,
            &values,
            false,
        )
        .unwrap();

        let parts: Vec<&str> = spawner.ran[0].split(SEP).collect();
        // `x` lands where the placeholder is, not tacked on the end.
        assert_eq!(parts, vec!["prog", "x", "--tail"]);
    }

    /// The reason `run_post` exists: cleanup that a final line of `run` could
    /// never reach, because a failing task stops before it.
    #[test]
    fn teardown_runs_even_when_the_task_body_failed() {
        let set = set_from(
            r#"
[e2e]
run = "pytest"
run_post = "stop-db"
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("pytest".into(), 5);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            vec!["pytest", "stop-db"],
            "teardown must still run"
        );
        // The failure is still the task's outcome: cleaning up is not passing.
        assert_eq!(outcomes.last().unwrap().code, 5);
    }

    /// A timeout surfaces as an `Err`, and an early `?` would skip teardown --
    /// precisely when the runaway process left the most behind.
    #[test]
    fn teardown_runs_when_the_body_times_out() {
        let set = set_from(
            r#"
[e2e]
run = "pytest"
run_post = "stop-db"
timeout = "1s"
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner
            .error_on
            .insert("pytest".into(), "timed out after 1s".into());

        let error = execute(&built, Path::new("."), &mut spawner).unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");
        assert_eq!(
            spawner.ran,
            vec!["pytest", "stop-db"],
            "teardown must still run after a timeout: {:?}",
            spawner.ran
        );
    }

    #[test]
    fn teardown_also_runs_after_success() {
        let set = set_from(
            r#"
[e2e]
run = "pytest"
run_post = "stop-db"
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["pytest", "stop-db"]);
        assert_eq!(outcomes.last().unwrap().code, 0);
    }

    /// Nothing was set up, so nothing needs tearing down.
    #[test]
    fn teardown_is_skipped_when_a_dependency_failed_before_the_body_started() {
        let set = set_from(
            r#"
start = "start-db"

[e2e]
run = "pytest"
run_post = "stop-db"
depends = ["start"]
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("start-db".into(), 1);

        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            vec!["start-db"],
            "neither the body nor its teardown may run: {:?}",
            spawner.ran
        );
    }

    /// osdk-specific: a task skipped as up to date never started, so its
    /// teardown has nothing to undo. mise has no incrementality and so cannot
    /// hit this case.
    #[test]
    fn teardown_is_skipped_when_freshness_skipped_the_task() {
        use crate::tasks::freshness::FreshnessState;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_file(root, "src/a.rs", "fn a() {}");

        let set = set_from(
            r#"
[build]
run = "compile"
run_post = "cleanup"
sources = ["src/**/*.rs"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut state = FreshnessState::default();

        let mut spawner = RecordingSpawner::default();
        execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert_eq!(spawner.ran, vec!["compile", "cleanup"], "first run");

        let mut spawner = RecordingSpawner::default();
        let outcomes =
            execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert!(outcomes[0].skipped);
        assert!(
            spawner.ran.is_empty(),
            "a skipped task must not run its teardown: {:?}",
            spawner.ran
        );
    }

    /// A clean body with broken cleanup is not a success: the machine is not in
    /// the state the task promised.
    #[test]
    fn a_failing_teardown_fails_the_task() {
        let set = set_from(
            r#"
[e2e]
run = "pytest"
run_post = "stop-db"
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("stop-db".into(), 7);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(outcomes.last().unwrap().code, 7);
    }

    /// The body's exit code wins: cleanup succeeding does not rescue a failed
    /// test run.
    #[test]
    fn the_bodys_failure_outranks_a_later_teardown_failure() {
        let set = set_from(
            r#"
[e2e]
run = "pytest"
run_post = "stop-db"
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("pytest".into(), 3);
        spawner.fail.insert("stop-db".into(), 9);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            outcomes.last().unwrap().code,
            3,
            "the body's code identifies what actually went wrong"
        );
    }

    /// Stopping at the first failed teardown step would strand exactly the
    /// resources this feature exists to release.
    #[test]
    fn every_teardown_step_runs_even_after_one_fails() {
        let set = set_from(
            r#"
[e2e]
run = "pytest"
run_post = ["stop-db", "remove-tmp", "notify"]
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("stop-db".into(), 2);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            vec!["pytest", "stop-db", "remove-tmp", "notify"]
        );
        assert_eq!(outcomes.last().unwrap().code, 2);
    }

    /// The common case needs no separate task, but a shared teardown can still
    /// reference one.
    #[test]
    fn teardown_can_reference_tasks_as_well_as_commands() {
        let set = set_from(
            r#"
cleanup = "do-cleanup"

[e2e]
run = "pytest"
run_post = [{ tasks = ["cleanup"] }]
"#,
        );
        let built = plan(&set, "e2e").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["pytest", "do-cleanup"]);
    }

    #[test]
    fn a_fresh_task_is_skipped_and_a_changed_source_reruns_it() {
        use crate::tasks::freshness::FreshnessState;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_file(root, "src/a.rs", "fn a() {}");

        let set = set_from(
            r#"
[build]
run = "compile"
sources = ["src/**/*.rs"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut state = FreshnessState::default();

        // First run: nothing recorded yet, so it must execute.
        let mut spawner = RecordingSpawner::default();
        let outcomes =
            execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert_eq!(spawner.ran, vec!["compile"]);
        assert!(!outcomes[0].skipped);

        // Second run with untouched inputs: skipped, and no process spawned.
        let mut spawner = RecordingSpawner::default();
        let outcomes =
            execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert!(spawner.ran.is_empty(), "ran anyway: {:?}", spawner.ran);
        assert!(outcomes[0].skipped);

        // Touch a source: it runs again.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_file(root, "src/a.rs", "fn a() { changed }");
        let mut spawner = RecordingSpawner::default();
        execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert_eq!(spawner.ran, vec!["compile"]);
    }

    #[test]
    fn changing_task_arguments_reruns_only_the_named_task() {
        use crate::tasks::args::Values;
        use crate::tasks::freshness::{Freshness, FreshnessState};

        for mode in [Freshness::Hash, Freshness::Mtime] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            write_file(root, "input.txt", "fixture");
            let mut set = set_from(
                r#"
[prepare]
run = "prepare"
sources = ["input.txt"]

[member]
run = "member"
sources = ["input.txt"]

[build]
run = [{ argv = ["build", "{{variant}}", "{{args}}"] }, { tasks = ["member"] }]
depends = ["prepare"]
sources = ["input.txt"]
"#,
            );
            for task in set.tasks.values_mut() {
                task.freshness = mode;
            }
            let built = plan(&set, "build").unwrap();
            let mut state = FreshnessState::default();
            let mut run = |variant: &str, rest: &[&str]| {
                let values = Values {
                    named: BTreeMap::from([("variant".into(), variant.into())]),
                    rest: rest.iter().map(|value| (*value).into()).collect(),
                };
                let mut spawner = RecordingSpawner::default();
                let outcomes = execute_full(
                    &built,
                    root,
                    &mut spawner,
                    &mut Some(&mut state),
                    &values,
                    true,
                )
                .unwrap();
                let skipped: Vec<_> = outcomes.iter().map(|outcome| outcome.skipped).collect();
                (spawner.ran, skipped)
            };

            let (ran, skipped) = run("debug", &["two words"]);
            assert_eq!(
                ran,
                ["prepare", "build\u{1f}debug\u{1f}two words", "member"]
            );
            assert_eq!(skipped, [false, false]);

            let (ran, skipped) = run("debug", &["two words"]);
            assert!(ran.is_empty(), "{mode:?}: {ran:?}");
            assert_eq!(skipped, [true, true]);

            let (ran, skipped) = run("release", &["two words"]);
            assert_eq!(ran, ["build\u{1f}release\u{1f}two words"], "{mode:?}");
            assert_eq!(skipped, [true, false]);

            let (ran, skipped) = run("release", &["two", "words"]);
            assert_eq!(ran, ["build\u{1f}release\u{1f}two\u{1f}words"], "{mode:?}");
            assert_eq!(skipped, [true, false]);

            let member = plan(&set, "member").unwrap();
            let mut spawner = RecordingSpawner::default();
            let outcomes =
                execute_with_freshness(&member, root, &mut spawner, &mut Some(&mut state)).unwrap();
            assert!(outcomes[0].skipped && spawner.ran.is_empty(), "{mode:?}");
        }
    }

    /// A failed run must not be recorded, or the next invocation skips a task
    /// that never succeeded -- the worst possible direction for this feature.
    #[test]
    fn a_failing_task_is_not_recorded_as_up_to_date() {
        use crate::tasks::freshness::FreshnessState;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_file(root, "src/a.rs", "fn a() {}");

        let set = set_from(
            r#"
[build]
run = "compile"
sources = ["src/**/*.rs"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut state = FreshnessState::default();

        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("compile".into(), 1);
        let outcomes =
            execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert_eq!(outcomes[0].code, 1);

        // Next invocation must try again rather than declare victory.
        let mut spawner = RecordingSpawner::default();
        execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert_eq!(
            spawner.ran,
            vec!["compile"],
            "a failed task must not be skipped"
        );
    }

    /// Freshness is per task: a fresh dependency is skipped while its dependent
    /// still runs. Skipping the whole plan would make `sources` useless.
    #[test]
    fn a_fresh_dependency_is_skipped_but_its_dependent_still_runs() {
        use crate::tasks::freshness::FreshnessState;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_file(root, "src/a.rs", "fn a() {}");

        let set = set_from(
            r#"
[codegen]
run = "generate"
sources = ["src/**/*.rs"]

[build]
run = "compile"
depends = ["codegen"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut state = FreshnessState::default();

        let mut spawner = RecordingSpawner::default();
        execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        assert_eq!(spawner.ran, vec!["generate", "compile"]);

        let mut spawner = RecordingSpawner::default();
        execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state)).unwrap();
        // codegen is fresh; build has no sources so it always runs.
        assert_eq!(spawner.ran, vec!["compile"]);
    }

    /// Without a state store the runner must not silently skip anything.
    #[test]
    fn execute_without_state_never_skips() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_file(root, "src/a.rs", "fn a() {}");

        let set = set_from(
            r#"
[build]
run = "compile"
sources = ["src/**/*.rs"]
"#,
        );
        let built = plan(&set, "build").unwrap();

        for _ in 0..2 {
            let mut spawner = RecordingSpawner::default();
            let outcomes = execute(&built, root, &mut spawner).unwrap();
            assert_eq!(spawner.ran, vec!["compile"]);
            assert!(!outcomes[0].skipped);
        }
    }

    /// A typo in `sources` must stop the task, not make it vacuously fresh.
    #[test]
    fn a_sources_pattern_matching_nothing_fails_the_run() {
        use crate::tasks::freshness::FreshnessState;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_file(root, "src/a.rs", "fn a() {}");

        let set = set_from(
            r#"
[build]
run = "compile"
sources = ["src/**/*.typo"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut state = FreshnessState::default();
        let mut spawner = RecordingSpawner::default();

        let error = execute_with_freshness(&built, root, &mut spawner, &mut Some(&mut state))
            .unwrap_err()
            .to_string();
        assert!(error.contains("matched no files"), "{error}");
        assert!(spawner.ran.is_empty(), "must not run on a bad pattern");
    }

    #[test]
    fn a_failing_step_stops_the_task_and_later_steps_do_not_run() {
        let set = set_from(
            r#"
[ci]
run = ["first", "second", "third"]
"#,
        );
        let built = plan(&set, "ci").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("second".into(), 3);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["first", "second"], "third must not run");
        assert_eq!(outcomes.last().unwrap().code, 3, "exit code must propagate");
    }

    #[test]
    fn ignore_error_lets_the_next_step_run_and_is_reported() {
        let set = set_from(
            r#"
[ci]
run = [{ cmd = "flaky", ignore_error = true }, "after"]
"#,
        );
        let built = plan(&set, "ci").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("flaky".into(), 1);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["flaky", "after"]);
        let outcome = outcomes.last().unwrap();
        assert_eq!(outcome.code, 0, "tolerated failure must not fail the task");
        // Tolerated is not the same as unnoticed.
        assert_eq!(outcome.tolerated_failures, vec!["flaky".to_string()]);
    }

    #[test]
    fn dependencies_run_before_the_task_that_needs_them() {
        let set = set_from(
            r#"
prep = "do-prep"

[build]
run = "do-build"
depends = ["prep"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["do-prep", "do-build"]);
    }

    #[test]
    fn a_failing_dependency_stops_the_dependent_task() {
        let set = set_from(
            r#"
prep = "do-prep"

[build]
run = "do-build"
depends = ["prep"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("do-prep".into(), 2);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["do-prep"], "dependent must not run");
        assert_eq!(outcomes.last().unwrap().code, 2);
    }

    #[test]
    fn a_referenced_task_runs_once_inside_its_parallel_step_not_twice() {
        // Planning has to include `a`/`b` so the parallel step can find their
        // commands, but including them must not also run them as if they were
        // ordinary prerequisites.
        let set = set_from(
            r#"
a = "run-a"
b = "run-b"

[all]
run = [{ tasks = ["a", "b"] }, "after"]
"#,
        );
        let built = plan(&set, "all").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();

        assert_eq!(
            spawner.ran.iter().filter(|c| *c == "run-a").count(),
            1,
            "referenced task ran {:?}",
            spawner.ran
        );
        assert_eq!(spawner.ran.last().map(String::as_str), Some("after"));
    }

    #[test]
    fn a_parallel_step_waits_for_its_tasks_and_surfaces_failure() {
        // This is the property `&` cannot provide: the runner waits and collects
        // the exit code instead of orphaning a background process.
        let set = set_from(
            r#"
a = "run-a"
b = "run-b"

[all]
run = [{ tasks = ["a", "b"] }, "after"]
"#,
        );
        let built = plan(&set, "all").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("run-b".into(), 7);

        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert!(spawner.ran.contains(&"run-a".to_string()));
        assert!(spawner.ran.contains(&"run-b".to_string()));
        assert!(
            !spawner.ran.contains(&"after".to_string()),
            "must not continue past a failed parallel step"
        );
        assert_eq!(outcomes.last().unwrap().code, 7);
    }

    /// The distinction from `depends`: naming a task that is not scheduled has
    /// no effect at all, rather than pulling it in.
    #[test]
    fn wait_for_does_not_schedule_a_task_that_was_not_already_included() {
        let set = set_from(
            r#"
migrate = "run-migrate"

[serve]
run = "run-serve"
wait_for = ["migrate"]
"#,
        );
        let built = plan(&set, "serve").unwrap();
        let names: Vec<&str> = built.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["serve"], "wait_for must not pull migrate in");

        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, vec!["run-serve"]);
    }

    /// When both are scheduled, the waiter goes second.
    #[test]
    fn wait_for_orders_two_tasks_that_are_both_in_the_plan() {
        let set = set_from(
            r#"
[migrate]
run = "run-migrate"

[serve]
run = "run-serve"
wait_for = ["migrate"]

[up]
run = "run-up"
depends = ["serve", "migrate"]
"#,
        );
        let built = plan(&set, "up").unwrap();
        let order: Vec<&str> = built.steps.iter().map(|s| s.name.as_str()).collect();
        let position = |name: &str| order.iter().position(|entry| *entry == name).unwrap();
        assert!(
            position("migrate") < position("serve"),
            "wait_for ignored: {order:?}"
        );
    }

    #[test]
    fn wait_for_keeps_shared_dependencies_ahead_of_both_consumers() {
        let set = set_from(
            r#"
prepare = { run = "prepare", alias = ["prep"], wait_for = ["db", "format", "missing"] }
left = { run = "left", depends = ["prep"] }
right = { run = "right", depends = ["prepare"] }
db = { run = "db", wait_for = ["format"] }
format = "format"
ci = { run = "ci", depends = ["left", "right", "db", "format"] }
"#,
        );
        let built = plan(&set, "ci").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(
            spawner.ran,
            ["format", "db", "prepare", "left", "right", "ci"]
        );
    }

    #[test]
    fn wait_for_cannot_reverse_a_hard_dependency_even_in_a_cycle() {
        let set = set_from(
            r#"
prepare = { run = "prepare", wait_for = ["ci"] }
build = { run = "build", depends = ["prepare"] }
ci = { run = "ci", depends = ["build"] }
"#,
        );
        let built = plan(&set, "ci").unwrap();
        let mut spawner = RecordingSpawner::default();
        spawner.fail.insert("prepare".into(), 23);
        let outcomes = execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, ["prepare"]);
        assert_eq!(outcomes.last().unwrap().code, 23);
    }

    /// `depends` still wins on membership: it schedules, `wait_for` only sorts.
    #[test]
    fn depends_schedules_while_wait_for_only_reorders() {
        let set = set_from(
            r#"
[a]
run = "run-a"

[b]
run = "run-b"
depends = ["a"]
wait_for = ["ghost"]
"#,
        );
        let built = plan(&set, "b").unwrap();
        let names: Vec<&str> = built.steps.iter().map(|s| s.name.as_str()).collect();
        // `a` is present because of depends; `ghost` does not exist at all and
        // that is not an error.
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn wait_for_preserves_constraints_outside_a_cycle() {
        let set = set_from(
            r#"
waiter = { run = "waiter", wait_for = ["second"] }
first = { run = "first", wait_for = ["second"] }
second = { run = "second", wait_for = ["first"] }
all = { run = "all", depends = ["waiter", "first", "second"] }
"#,
        );
        let built = plan(&set, "all").unwrap();
        let mut spawner = RecordingSpawner::default();
        execute(&built, Path::new("."), &mut spawner).unwrap();
        assert_eq!(spawner.ran, ["first", "second", "waiter", "all"]);
    }

    /// Two hints that contradict each other must not hang or refuse to run.
    #[test]
    fn contradictory_wait_for_hints_still_produce_a_plan() {
        let set = set_from(
            r#"
[a]
run = "run-a"
wait_for = ["b"]

[b]
run = "run-b"
wait_for = ["a"]

[both]
run = "run-both"
depends = ["a", "b"]
"#,
        );
        let built = plan(&set, "both").unwrap();
        let names: Vec<&str> = built.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(names.contains(&"both"));
    }

    #[test]
    fn plan_lists_dependencies_before_dependents() {
        let set = set_from(
            r#"
prep = "echo prep"

[build]
run = "echo build"
depends = ["prep"]
"#,
        );
        let built = plan(&set, "build").unwrap();
        let names: Vec<&str> = built.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["prep", "build"]);
    }

    #[test]
    fn unknown_task_and_filtered_task_get_different_messages() {
        let set = set_from(r#"build = "echo build""#);
        let error = plan(&set, "nope").unwrap_err().to_string();
        assert!(error.contains("unknown task"), "{error}");

        // A task excluded by `when` must not be reported as unknown: the reader
        // would go hunting for a typo instead of reading the filter.
        let mut filtered = TaskSet::default();
        let other_os = if cfg!(windows) { "linux" } else { "windows" };
        let entries: BTreeMap<String, TaskEntry> = toml::from_str(&format!(
            "[only]\nrun = \"x\"\nwhen = {{ os = \"{other_os}\" }}\n"
        ))
        .unwrap();
        filtered.apply(entries).unwrap();
        let error = plan(&filtered, "only").unwrap_err().to_string();
        assert!(error.contains("not available on this platform"), "{error}");
        assert!(!error.contains("unknown task"), "{error}");
    }

    #[test]
    fn ignore_error_survives_into_the_plan() {
        let set = set_from(
            r#"
[ci]
run = [{ cmd = "flaky", ignore_error = true }, "strict"]
"#,
        );
        let built = plan(&set, "ci").unwrap();
        let steps = &built.steps[0].commands;
        assert!(matches!(
            steps[0],
            PlannedStep::Command {
                ignore_error: true,
                ..
            }
        ));
        assert!(matches!(
            steps[1],
            PlannedStep::Command {
                ignore_error: false,
                ..
            }
        ));
    }

    #[test]
    fn parallel_step_stays_a_distinct_kind() {
        let set = set_from(
            r#"
a = "echo a"
b = "echo b"

[all]
run = ["echo start", { tasks = ["a", "b"] }, "echo done"]
"#,
        );
        let built = plan(&set, "all").unwrap();
        let all = built.steps.iter().find(|t| t.name == "all").unwrap();
        assert_eq!(all.commands.len(), 3);
        assert_eq!(
            all.commands[1],
            PlannedStep::Parallel {
                tasks: vec!["a".into(), "b".into()]
            }
        );
        // The surrounding commands stay ordered around it.
        assert_eq!(commands_of(&built, "all"), vec!["echo start", "echo done"]);
    }

    #[test]
    fn task_shell_overrides_task_config_which_overrides_the_default() {
        let mut set = set_from(
            r#"
plain = "echo plain"

[custom]
run = "echo custom"
shell = "pwsh -Command"
"#,
        );
        let built = plan(&set, "plain").unwrap();
        let PlannedStep::Command { shell, .. } = &built.steps[0].commands[0] else {
            panic!("expected a command");
        };
        assert_eq!(*shell, default_shell());

        let built = plan(&set, "custom").unwrap();
        let PlannedStep::Command { shell, .. } = &built.steps[0].commands[0] else {
            panic!("expected a command");
        };
        assert_eq!(shell.as_slice(), ["pwsh", "-Command"]);

        set.apply_config(crate::tasks::TaskConfig {
            shell: Some("bash -c".into()),
            dir: None,
            ..Default::default()
        });
        let built = plan(&set, "plain").unwrap();
        let PlannedStep::Command { shell, .. } = &built.steps[0].commands[0] else {
            panic!("expected a command");
        };
        assert_eq!(shell.as_slice(), ["bash", "-c"]);
    }

    #[test]
    fn default_shell_is_cmd_on_windows_and_sh_elsewhere() {
        // Guards the Windows premise: picking `sh` would work on a machine that
        // happens to have it and fail on a clean one.
        if cfg!(windows) {
            assert_eq!(default_shell()[0], "cmd");
        } else {
            assert_eq!(default_shell()[0], "sh");
        }
    }

    #[test]
    fn empty_shell_setting_is_rejected() {
        assert!(parse_shell("   ").is_err());
        assert_eq!(parse_shell("sh -c").unwrap(), vec!["sh", "-c"]);
    }

    #[test]
    fn task_env_sets_the_marker_and_orders_overrides() {
        let mut env = TaskEnv::default();
        env.set_vars.insert("JAVA_HOME".into(), "/jdk".into());
        env.set_vars
            .insert("SHARED".into(), "from-activation".into());
        env.path_prepend.push(PathBuf::from("/managed/bin"));

        let def: TaskDef = toml::from_str("run = \"x\"\n[env]\nSHARED = \"from-task\"\n").unwrap();
        let mut command = Command::new("echo");
        env.apply(
            &mut command,
            &def,
            "demo",
            "/usr/bin",
            Path::new("/projects/demo"),
        );

        let vars: BTreeMap<String, String> = command
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into(), v?.to_string_lossy().into())))
            .collect();

        assert_eq!(vars.get("JAVA_HOME").map(String::as_str), Some("/jdk"));
        assert_eq!(vars.get(TASK_MARKER).map(String::as_str), Some("1"));
        assert_eq!(vars.get(TASK_NAME_VAR).map(String::as_str), Some("demo"));
        assert_eq!(
            vars.get(TASK_ROOT_VAR).map(PathBuf::from),
            Some(PathBuf::from("/projects/demo"))
        );
        // The task's own env wins over the activation delta.
        assert_eq!(vars.get("SHARED").map(String::as_str), Some("from-task"));
        // PATH keeps the managed dir first and the inherited entries after.
        let path = vars.get("PATH").expect("PATH set");
        assert!(path.starts_with(&PathBuf::from("/managed/bin").to_string_lossy().to_string()));
        assert!(path.contains("/usr/bin"));
    }

    #[test]
    fn dir_resolves_against_the_config_root_but_absolute_wins() {
        let root = Path::new(if cfg!(windows) { r"C:\proj" } else { "/proj" });
        assert_eq!(resolve_dir(root, None), root);
        assert_eq!(resolve_dir(root, Some("sub")), root.join("sub"));

        let absolute = if cfg!(windows) { r"C:\other" } else { "/other" };
        assert_eq!(resolve_dir(root, Some(absolute)), PathBuf::from(absolute));
    }

    #[cfg(feature = "scripts")]
    #[test]
    fn lua_receives_unflattened_remaining_arguments() {
        let temp = tempfile::tempdir().unwrap();
        let values = crate::tasks::args::Values {
            named: BTreeMap::from([("mode".into(), "release build".into())]),
            rest: vec!["one argument".into(), "second".into()],
        };
        let mut spawner = ProcessSpawner {
            env: TaskEnv::default(),
            defs: BTreeMap::new(),
            base_path: std::env::var("PATH").unwrap_or_default(),
            timeout: None,
            project_root: temp.path().to_path_buf(),
            arguments: ("demo".into(), values),
        };

        let source = "return osdk.args.mode == 'release build' \
            and #osdk.argv == 2 \
            and osdk.argv[1] == 'one argument' \
            and osdk.argv[2] == 'second' and 0 or 1";
        assert_eq!(spawner.run_lua("demo", source, temp.path()).unwrap(), 0);
    }

    #[cfg(feature = "scripts")]
    #[test]
    fn a_lua_file_uses_the_embedded_runtime_and_receives_arguments() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("generate.lua");
        std::fs::write(
            &script,
            "write(join(dir, 'result.txt'), argv[1]); return 0\n",
        )
        .unwrap();

        let mut set = TaskSet::default();
        set.apply(BTreeMap::from([(
            "generate".into(),
            crate::tasks::TaskEntry::Full(Box::new(TaskDef {
                file: Some(script.to_string_lossy().into_owned()),
                ..TaskDef::default()
            })),
        )]))
        .unwrap();
        let built = plan(&set, "generate").unwrap();
        assert!(matches!(
            built.steps[0].commands[0],
            PlannedStep::LuaFile { .. }
        ));

        let values = crate::tasks::args::Values {
            named: BTreeMap::new(),
            rest: vec!["from argv".into()],
        };
        let mut spawner = ProcessSpawner {
            env: TaskEnv::default(),
            defs: set.tasks.clone(),
            base_path: std::env::var("PATH").unwrap_or_default(),
            timeout: None,
            project_root: temp.path().to_path_buf(),
            arguments: (built.root.clone(), values.clone()),
        };
        let outcomes =
            execute_full(&built, temp.path(), &mut spawner, &mut None, &values, false).unwrap();

        assert_eq!(outcomes[0].code, 0);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("result.txt")).unwrap(),
            "from argv"
        );
    }

    #[test]
    fn cycles_are_rejected_by_plan_not_discovered_while_running() {
        let set = set_from(
            r#"
[a]
run = "echo a"
depends = ["b"]

[b]
run = "echo b"
depends = ["a"]
"#,
        );
        let error = plan(&set, "a").unwrap_err().to_string();
        assert!(error.contains("cycle"), "{error}");
    }
}
