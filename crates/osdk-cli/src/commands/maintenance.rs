//! `maintenance` command handlers (split from commands.rs).

use super::*;
use osdk_core::store::Cas;

/// `osdk self ...`: operations on the osdk installation itself.
pub async fn self_command(app: &mut App, command: crate::cli::SelfCommand) -> Result<()> {
    match command {
        crate::cli::SelfCommand::Upgrade {
            version,
            dry_run,
            force,
        } => self_upgrade(app, version, dry_run, force).await,
    }
}

pub(crate) async fn self_upgrade(
    app: &mut App,
    version: Option<String>,
    dry_run: bool,
    force: bool,
) -> Result<()> {
    use osdk_core::self_update;

    // Locate the installation before anything is downloaded: an osdk that
    // cannot find its own directory (a deleted or relocated binary) must say so
    // rather than fetch a release it has nowhere to put.
    let install_dir = self_update::install_dir()?;
    if !dry_run {
        // A previous upgrade on Windows may have left a running program's
        // backup behind. Try to clean it up when running a real upgrade.
        self_update::clean_replaced_programs(&install_dir);
    }

    apply_source_override(app, self_update::SOURCE_ID);
    if app.refresh_sources {
        self_update::refresh_sources(&app.ctx).await?;
    }
    // The same speed probe tool downloads use, so a user behind a slow route to
    // github.com upgrades through the ranked mirror instead of timing out.
    let sources = self_update::ranked_sources(&app.ctx).await?;
    tracing::info!(
        source = %sources.first().map(|source| source.id.as_str()).unwrap_or("none"),
        "selected source for the osdk upgrade"
    );

    let target = self_update::resolve_target(&app.ctx, version.as_deref(), &sources).await?;
    let current = self_update::CURRENT_VERSION;
    println!(
        "{}",
        t!(
            "msg.self_versions",
            current = current,
            available = target.version
        )
    );
    if let Some(source) = sources.first() {
        println!(
            "{}",
            t!("msg.self_source", id = source.id, url = source.download_url)
        );
    }

    let same_version = target.version == current;
    // An explicit `--version` is a deliberate choice, including a downgrade, so
    // only the implicit "latest" path treats "not newer" as nothing to do.
    let nothing_to_do = if version.is_some() {
        same_version
    } else {
        !self_update::is_newer(&target.version, current)
    };
    if nothing_to_do && !force {
        println!("{}", t!("msg.self_up_to_date", version = current));
        return Ok(());
    }
    if dry_run {
        println!("{}", t!("msg.self_dry_run", version = target.version));
        return Ok(());
    }

    println!("{}", t!("msg.self_upgrading", version = target.version));
    let staged = self_update::stage_release(&app.ctx, &target).await?;
    if !staged.checksum_verified() {
        println!("{}", t!("msg.self_checksum_missing", file = target.asset));
    }
    let replaced = self_update::install(&staged, &install_dir)?;

    println!(
        "{}",
        t!(
            "msg.self_upgraded",
            version = target.version,
            dir = install_dir.display()
        )
    );
    println!(
        "{}",
        t!("msg.self_programs", programs = replaced.join(", "))
    );
    Ok(())
}

pub async fn source(app: &mut App, command: SourceCommand) -> Result<()> {
    match command {
        SourceCommand::List { tool } => {
            let tool = canonical_source_tool(app, &tool)?;
            let sources = if tool == osdk_core::self_update::SOURCE_ID {
                osdk_core::self_update::effective_sources(&app.ctx)
            } else if tool == osdk_core::backend::go::GO_MODULE_PROXY_TOOL {
                osdk_core::backend::go::module_proxy_sources(&app.ctx)
            } else if let Ok(provider) = tool.parse::<osdk_core::model::ProviderId>() {
                osdk_core::model::source::effective_sources(&app.ctx, provider)
            } else {
                let backend = app.registry.get(&tool)?;
                // Show the ambient candidate too: `source list` is where a user
                // looks to understand why some mirror is being used.
                select::effective_sources_with_env(&app.ctx, backend.as_ref())?
            };
            let pin = app
                .ctx
                .config
                .tool_sources(&tool)
                .and_then(|t| t.pin.clone());
            println!(
                "{}",
                t!(
                    "msg.sources_header",
                    tool = tool,
                    mode = format!("{:?}", app.ctx.config.sources.selection)
                )
            );
            for s in sources {
                let marker = if Some(&s.id) == pin.as_ref() {
                    format!(" {}", t!("label.pinned"))
                } else {
                    String::new()
                };
                println!(
                    "  {:12} {:8} {}{}",
                    s.id,
                    select::kind_label(s.kind),
                    s.download_url,
                    marker
                );
            }
        }
        SourceCommand::Test { tool, model } => {
            let tool = canonical_source_tool(app, &tool)?;
            println!("{}", t!("msg.probing", tool = tool));
            let mut ranked = if tool == osdk_core::self_update::SOURCE_ID {
                if model.is_some() {
                    return Err(anyhow!("--model is only valid for model providers"));
                }
                osdk_core::self_update::refresh_sources(&app.ctx).await?
            } else if tool == osdk_core::backend::go::GO_MODULE_PROXY_TOOL {
                if model.is_some() {
                    return Err(anyhow!("--model is only valid for model providers"));
                }
                osdk_core::backend::go::refresh_module_proxy_sources(&app.ctx).await?
            } else if let Ok(provider) = tool.parse::<osdk_core::model::ProviderId>() {
                let model = model.ok_or_else(|| {
                    anyhow!("`osdk source test {tool}` requires --model owner/repo@revision")
                })?;
                let reference = model_reference(provider, &model)?;
                osdk_core::model::source::refresh(&app.ctx, &reference).await?
            } else {
                if model.is_some() {
                    return Err(anyhow!("--model is only valid for model providers"));
                }
                let backend = app.registry.get(&tool)?;
                select::refresh(&app.ctx, backend.as_ref()).await?
            };
            ranked.sort_by(|a, b| b.score().total_cmp(&a.score()));
            for (i, r) in ranked.iter().enumerate() {
                if r.ok {
                    println!(
                        "  {}. {:12} {:>10}/s  ttfb {}ms",
                        i + 1,
                        r.source_id,
                        human_bytes(r.throughput as u64),
                        r.ttfb_ms
                    );
                } else {
                    println!("  -. {:12} {}", r.source_id, t!("msg.unreachable"));
                }
            }
        }
        SourceCommand::Add {
            tool,
            id,
            download_url,
            index_url,
            forward_credentials,
        } => {
            let tool = canonical_source_tool(app, &tool)?;
            crate::config_edit::add_custom_source(
                &app.ctx,
                &tool,
                &id,
                &download_url,
                index_url.as_deref(),
                forward_credentials,
            )?;
            println!("{}", t!("msg.source_added", id = id, tool = tool));
        }
        SourceCommand::Remove { tool, id } => {
            let tool = canonical_source_tool(app, &tool)?;
            let removed = crate::config_edit::remove_custom_source(&app.ctx, &tool, &id)?;
            if removed {
                println!("{}", t!("msg.source_removed", id = id, tool = tool));
            } else {
                println!("{}", t!("msg.source_not_found", id = id, tool = tool));
            }
        }
        SourceCommand::Pin { tool, id } => {
            let tool = canonical_source_tool(app, &tool)?;
            let known = if tool == osdk_core::self_update::SOURCE_ID {
                osdk_core::self_update::effective_sources(&app.ctx)
                    .iter()
                    .any(|source| source.id == id)
            } else if tool == osdk_core::backend::go::GO_MODULE_PROXY_TOOL {
                osdk_core::backend::go::module_proxy_sources(&app.ctx)
                    .iter()
                    .any(|source| source.id == id)
            } else if let Ok(provider) = tool.parse::<osdk_core::model::ProviderId>() {
                osdk_core::model::source::effective_sources(&app.ctx, provider)
                    .iter()
                    .any(|source| source.id == id)
            } else {
                let backend = app.registry.get(&tool)?;
                // Show the ambient candidate too: `source list` is where a user
                // looks to understand why some mirror is being used.
                select::effective_sources_with_env(&app.ctx, backend.as_ref())?
                    .iter()
                    .any(|source| source.id == id)
            };
            if !known {
                return Err(anyhow!(t!("err.unknown_source", id = id, tool = tool)));
            }
            crate::config_edit::set_source_pin(&app.ctx, &tool, Some(&id))?;
            println!("{}", t!("msg.source_pinned", tool = tool, id = id));
            if tool == "rust"
                && !osdk_core::backend::rust::RustBackend::isolated_rustup_present(&app.ctx)
            {
                println!("{}", t!("msg.rust_pin_needs_managed_toolchain"));
            }
        }
        SourceCommand::Unpin { tool } => {
            let tool = canonical_source_tool(app, &tool)?;
            crate::config_edit::set_source_pin(&app.ctx, &tool, None)?;
            println!("{}", t!("msg.source_unpinned", tool = tool));
        }
    }
    Ok(())
}

pub(crate) fn canonical_source_tool(app: &App, tool: &str) -> Result<String> {
    // `self` is osdk's own release download. It is not a backend, so the
    // registry cannot canonicalize it, but it does carry per-tool source
    // configuration and must stay reachable from `osdk source ...`.
    if tool == osdk_core::self_update::SOURCE_ID {
        return Ok(tool.to_string());
    }
    // `go-modules` is the GOPROXY the go command uses for module downloads. It
    // is not a backend either -- `[sources.go]` selects the toolchain archive
    // host, which is a different service -- but it carries the same per-tool
    // source configuration and must be reachable from `osdk source ...`.
    if tool == osdk_core::backend::go::GO_MODULE_PROXY_TOOL {
        return Ok(tool.to_string());
    }
    match tool.parse::<osdk_core::model::ProviderId>() {
        Ok(provider) => Ok(provider.as_str().to_string()),
        Err(_) => Ok(app.registry.get(tool)?.id().to_string()),
    }
}

pub fn activate(app: &App, shell: String) -> Result<()> {
    let sh: osdk_core::activate::Shell = shell.parse().map_err(|e| anyhow!("{e}"))?;
    // Reference the osdk binary by its current path so the snippet is portable.
    let bin = std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "osdk".to_string());
    print!("{}", osdk_core::activate::activation_script(sh, &bin));
    let _ = app; // app unused beyond validation
    Ok(())
}

pub fn deactivate(shell: String) -> Result<()> {
    let shell: osdk_core::activate::Shell = shell.parse().map_err(|e| anyhow!("{e}"))?;
    print!("{}", osdk_core::activate::deactivation_script(shell));
    Ok(())
}

pub fn hook_env(app: &App, shell: String) -> Result<()> {
    use osdk_core::activate::{render_missing_warned, MISSING_WARNED_VAR};
    let sh: osdk_core::activate::Shell = shell.parse().map_err(|e| anyhow!("{e}"))?;
    let cwd = std::env::current_dir()?;
    // Printed above a prompt, a bare "no installed python version matches"
    // names neither osdk nor the way out.
    let (delta, missing) =
        project_environment_allowing_missing(app, &cwd, None).map_err(|error| {
            let reason = error
                .downcast_ref::<osdk_core::Error>()
                .map(|error| error.localized())
                .unwrap_or_else(|| format!("{error:#}"));
            anyhow!(t!(
                "err.hook_env_failed",
                dir = cwd.display(),
                error = reason
            ))
        })?;
    print!("{}", osdk_core::activate::render_hook_env(sh, &delta));
    // A missing pinned tool no longer blocks the rest of the directory; say
    // which one once per directory and set, not above every prompt.
    let warned = std::env::var(MISSING_WARNED_VAR).ok();
    if missing.is_empty() {
        if warned.is_some() {
            print!("{}", render_missing_warned(sh, None));
        }
    } else {
        let tools = missing
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let key = format!("{}|{tools}", cwd.display());
        if warned.as_deref() != Some(key.as_str()) {
            eprintln!(
                "{}",
                t!(
                    "warn.activation_missing_tools",
                    dir = cwd.display(),
                    tools = tools
                )
            );
            print!("{}", render_missing_warned(sh, Some(&key)));
        }
    }
    Ok(())
}

/// The environment an activated shell has in `cwd`, warning on stderr about
/// pinned tools that are not installed.
///
/// One function for every consumer -- the prompt hook, tasks, `osdk env` and a
/// tool-less `osdk exec` -- so a process started without a shell hook sees
/// exactly what an activated shell would, and none of them can quietly drop a
/// layer the others keep. That includes how a missing pin is treated: an
/// activated shell activates everything else and says what is missing, so
/// these do too. Failing instead meant one declared-but-unused tool (an
/// Android-only SDK on a CI job that never builds Android) stopped every
/// command before it ran, while the same command typed into an activated
/// shell worked. A consumer that knows which tools it needs -- a task's
/// `tools` -- enforces those itself; see [`task_environment`].
pub(crate) fn project_environment(
    app: &App,
    cwd: &std::path::Path,
    command: Option<&str>,
) -> Result<osdk_core::activate::EnvDelta> {
    let (delta, missing) = project_environment_allowing_missing(app, cwd, command)?;
    warn_missing_tools(cwd, &missing);
    Ok(delta)
}

fn warn_missing_tools(cwd: &std::path::Path, missing: &[osdk_core::activate::MissingTool]) {
    if missing.is_empty() {
        return;
    }
    let tools = missing
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    eprintln!(
        "{}",
        t!(
            "warn.activation_missing_tools",
            dir = cwd.display(),
            tools = tools
        )
    );
}

/// The environment with the pinned tools that are not installed reported
/// rather than warned about, for callers that decide what a missing one means.
fn project_environment_allowing_missing(
    app: &App,
    cwd: &std::path::Path,
    command: Option<&str>,
) -> Result<(
    osdk_core::activate::EnvDelta,
    Vec<osdk_core::activate::MissingTool>,
)> {
    let (delta, missing) =
        osdk_core::activate::compute_env_delta_for_command(&app.ctx, &app.registry, cwd, command)?;
    Ok((with_shared_layers(app, delta), missing))
}

fn with_shared_layers(
    app: &App,
    mut delta: osdk_core::activate::EnvDelta,
) -> osdk_core::activate::EnvDelta {
    // Layer 2: downstream package caches (only vars the user hasn't set).
    let cache_vars = osdk_core::cache::cache_env(
        &app.ctx.dirs.cache,
        &|tool| app.ctx.config.settings.effective_override_env(tool),
        |k| std::env::var(k).ok(),
    );
    delta.set_vars.extend(cache_vars);
    // Layer 3: globally-enabled model provider adapters.
    let model_vars = osdk_core::model::env::configured_env(&app.ctx, |key| std::env::var(key).ok());
    delta.set_vars.extend(model_vars);
    delta
        .unset_vars
        .retain(|key| !delta.set_vars.contains_key(key));
    delta
}

/// `osdk env`: print the directory's environment for a caller without a hook.
pub fn env(app: &App, format: crate::cli::EnvFormat) -> Result<()> {
    use crate::cli::EnvFormat;
    use osdk_core::activate::Shell;
    let cwd = std::env::current_dir()?;
    let mut delta = project_environment(app, &cwd, None)?;
    if delta.set_vars.contains_key("CARGO_HOME") {
        if let Some(home) =
            osdk_core::backend::cargo_package::user_cargo_home_override(&app.ctx, |key| {
                std::env::var_os(key)
            })
        {
            delta.set_vars.insert(
                "OSDK_ORIG_CARGO_HOME".into(),
                home.to_string_lossy().into_owned(),
            );
        }
    }
    let shell = match format {
        EnvFormat::Bash => Some(Shell::Bash),
        EnvFormat::Zsh => Some(Shell::Zsh),
        EnvFormat::Fish => Some(Shell::Fish),
        EnvFormat::Powershell => Some(Shell::Powershell),
        EnvFormat::Dotenv | EnvFormat::Json => None,
    };
    if let Some(shell) = shell {
        print!("{}", osdk_core::activate::render_env_exports(shell, &delta));
        return Ok(());
    }
    // A file format cannot refer to the PATH it is loaded into, so it gets the
    // ambient one: an outer activation's entries are not baked in for good.
    let vars = osdk_core::activate::env_assignments(&delta, &osdk_core::execution::ambient_path())?;
    if format == EnvFormat::Json {
        println!("{}", serde_json::to_string_pretty(&vars)?);
    } else {
        print!("{}", render_dotenv(&vars)?);
    }
    Ok(())
}

/// Render `KEY=VALUE` lines, unquoted.
///
/// Unquoted because readers disagree about quotes: `docker --env-file` keeps
/// them as part of the value while most dotenv parsers strip them, so a quoted
/// `PATH` would reach a container with literal quote characters in it. The
/// one value that cannot be written unquoted is a multi-line one, and that is
/// refused rather than truncated at the first newline.
fn render_dotenv(vars: &std::collections::BTreeMap<String, String>) -> Result<String> {
    let mut out = String::new();
    for (key, value) in vars {
        if value.contains(['\n', '\r']) {
            return Err(anyhow!(
                "`{key}` spans several lines, which a dotenv file cannot hold; use `osdk env --format json`"
            ));
        }
        out.push_str(&format!("{key}={value}\n"));
    }
    Ok(out)
}

/// Compute the environment a task runs with.
///
/// This is deliberately the same three layers `hook-env` renders into the shell
/// (activation delta, package caches, model providers) rather than a reduced
/// set. osdk does **not** launch tasks with `-NoProfile` the way mise does: its
/// shims sit on the persistent PATH, but `JAVA_HOME`/`GOROOT`-style exports come
/// from the profile hook, so suppressing the profile would quietly drop them and
/// hide any tool that `ShimSettings` excluded from shim generation. Injecting
/// the environment here gets both halves: the task sees what it declared, and no
/// stale outer activation can shadow it.
///
/// Missing tools split in two. The ones the plan's tasks declare in `tools` were
/// just installed by `ensure_task_tools`, so one still missing here means the
/// task would run against whatever else is on PATH: that is an error. Any other
/// pinned tool is the activated shell's case -- warned about, not required.
pub(crate) fn task_environment(
    app: &App,
    cwd: &std::path::Path,
    required: &[ToolRequest],
) -> Result<osdk_core::tasks::runner::TaskEnv> {
    let (delta, missing) = project_environment_allowing_missing(app, cwd, None)?;
    if let Some(required) = first_required_missing(&missing, required) {
        return Err(anyhow!(t!(
            "err.no_installed_match",
            tool = required.tool,
            spec = required.spec
        )));
    }
    warn_missing_tools(cwd, &missing);
    let mut set_vars = delta.set_vars;
    if set_vars.contains_key("CARGO_HOME") {
        capture_original_cargo_home(
            &mut set_vars,
            std::env::var_os("CARGO_HOME"),
            std::env::var_os("OSDK_ORIG_CARGO_HOME_SET").is_some(),
        );
    }
    Ok(osdk_core::tasks::runner::TaskEnv {
        path_prepend: delta.path_prepend,
        set_vars,
    })
}

/// Record the caller's Cargo home before the task environment points
/// `CARGO_HOME` somewhere else.
///
/// A task runs with osdk's managed Cargo home, so a source or credential the
/// contributor configured in their own home would otherwise be invisible to
/// both Cargo and `scripts/cargo-source.py`. The shell hook already uses this
/// `OSDK_ORIG_<key>_{PRESENT,SET}` bookkeeping; tasks need the same snapshot.
/// A caller with no `CARGO_HOME` records `PRESENT=0`, which lets the helper fall
/// back to the platform default (`~/.cargo`). A caller that already had the
/// managed home (the Action exports it, a CI step set it) records that path: it
/// is the caller's effective home, and `prepare` populated it.
fn capture_original_cargo_home(
    set_vars: &mut std::collections::BTreeMap<String, String>,
    original: Option<std::ffi::OsString>,
    already_recorded: bool,
) {
    if already_recorded {
        // An active hook already saved the caller's value; the child inherits it.
        return;
    }
    let original = original
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    match original {
        Some(path) => {
            set_vars.insert(
                "OSDK_ORIG_CARGO_HOME".to_string(),
                path.to_string_lossy().into_owned(),
            );
            set_vars.insert("OSDK_ORIG_CARGO_HOME_PRESENT".to_string(), "1".into());
        }
        None => {
            set_vars.insert("OSDK_ORIG_CARGO_HOME_PRESENT".to_string(), "0".into());
        }
    }
    set_vars.insert("OSDK_ORIG_CARGO_HOME_SET".to_string(), "1".into());
}

/// The first missing tool a task declared in `tools`, which unlike any other
/// missing pin is an error.
fn first_required_missing<'a>(
    missing: &'a [osdk_core::activate::MissingTool],
    required: &[ToolRequest],
) -> Option<&'a osdk_core::activate::MissingTool> {
    missing.iter().find(|missing| {
        required
            .iter()
            .any(|request| request.backend == missing.tool)
    })
}

/// Where per-project freshness state lives.
///
/// Under the managed cache rather than beside `osdk.toml`: it is derived data,
/// not something a user edits or commits, and writing into the project would
/// mean every consumer needs a `.gitignore` entry. Keyed by the config path so
/// two projects cannot collide.
pub(crate) fn freshness_state_path(app: &App) -> std::path::PathBuf {
    osdk_core::tasks::freshness::state_path(
        &app.ctx.dirs.cache,
        app.ctx.config.project_config_path.as_deref(),
    )
}

/// Directory that task-relative paths resolve against.
///
/// The config file's own directory, not the shell's cwd: a task means the same
/// thing wherever it is invoked from.
pub(crate) fn task_config_root(app: &App) -> std::path::PathBuf {
    // External binding: task relative paths resolve against the real project
    // tree, not the bundle directory.
    if let Some(ctx) = &app.ctx.config.project {
        if ctx.is_external() {
            return ctx.root.clone();
        }
    }
    app.ctx
        .config
        .project_config_path
        .as_ref()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()))
}

pub async fn run_task(
    app: &mut App,
    task: String,
    dry_run: bool,
    args: Vec<String>,
) -> Result<Option<std::process::ExitStatus>> {
    use osdk_core::tasks::runner;

    let set = &app.ctx.config.tasks;
    let plan = runner::plan(set, &task)?;

    // Parse against the named task's declaration, before anything runs: a bad
    // `choices` value or a missing required argument should not surface halfway
    // through a pipeline that already had effects.
    let spec = &set.tasks[&plan.root].spec;
    let has_spec = !spec.is_empty();
    let values = osdk_core::tasks::args::parse(&plan.root, spec, &args)?;

    let config_root = task_config_root(app);
    let tool_requests = task_tool_requests(app, &plan)?;

    if dry_run {
        // Showing the freshness verdict is the point of --dry-run for an
        // incremental task: "what would run" and "why" are the same question.
        let state = osdk_core::tasks::freshness::FreshnessState::load(&freshness_state_path(app))?;
        // Substitute arguments first. A preview that still shows `{{env}}`
        // describes the template, not the command -- and the whole purpose of
        // --dry-run is seeing what will actually happen.
        let previewed = runner::resolve_for_preview(&plan, &values, has_spec)?;
        for planned in previewed.steps.iter().filter(|step| step.standalone) {
            let verdict = osdk_core::tasks::freshness::decide(
                &previewed.freshness_inputs(planned, &config_root, &values),
                &state,
            )?;
            match verdict.reason() {
                Some(reason) => println!("{}:  ({reason})", planned.name),
                None => {
                    println!("{}:  (up to date, would be skipped)", planned.name);
                    continue;
                }
            }
            if !planned.tools.is_empty() {
                println!("  tools: {}", planned.tools.join(", "));
            }
            for step in &planned.commands {
                match step {
                    runner::PlannedStep::Command {
                        command,
                        ignore_error,
                        ..
                    } => {
                        let suffix = if *ignore_error {
                            osdk_core::i18n::tr("task.failure_ignored")
                        } else {
                            String::new()
                        };
                        println!("  $ {command}{suffix}");
                    }
                    runner::PlannedStep::Argv { argv, ignore_error } => {
                        let suffix = if *ignore_error {
                            osdk_core::i18n::tr("task.failure_ignored")
                        } else {
                            String::new()
                        };
                        // Quote entries containing spaces so the preview shows
                        // argument boundaries, which is the point of argv.
                        let rendered: Vec<String> = argv
                            .iter()
                            .map(|entry| {
                                if entry.contains(char::is_whitespace) {
                                    format!("{entry:?}")
                                } else {
                                    entry.clone()
                                }
                            })
                            .collect();
                        println!("  > {}{suffix}", rendered.join(" "));
                    }
                    #[cfg(feature = "scripts")]
                    runner::PlannedStep::Lua { source } => {
                        // Show the first line plus a count: a preview that
                        // hides the script entirely would not say what runs,
                        // and dumping 40 lines would bury the rest of the plan.
                        let lines = source.lines().count();
                        let first = source.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                        println!("  lua ({lines} lines): {}", first.trim());
                    }
                    #[cfg(feature = "scripts")]
                    runner::PlannedStep::LuaFile { path } => {
                        println!("  lua file: {}", path.display());
                    }
                    runner::PlannedStep::Parallel { tasks } => {
                        println!("  || {}", tasks.join(", "));
                    }
                }
            }
        }
        return Ok(None);
    }

    let required = tool_requests.clone();
    ensure_task_tools(app, tool_requests).await?;

    let cwd = std::env::current_dir()?;
    let env = task_environment(app, &cwd, &required)?;
    // The PATH an activated shell would have here: its own entries go on top
    // of the inherited PATH minus whatever an outer activation added, as for
    // `osdk exec` and `osdk env`.
    let base_path = osdk_core::execution::ambient_path()
        .to_string_lossy()
        .into_owned();
    let defs = app.ctx.config.tasks.tasks.clone();

    let mut spawner = runner::ProcessSpawner {
        env,
        defs,
        base_path,
        arguments: (plan.root.clone(), values.clone()),
        // Set per task by the runner; this is just the initial value.
        timeout: None,
        project_root: config_root.clone(),
    };

    let state_path = freshness_state_path(app);
    let mut state = osdk_core::tasks::freshness::FreshnessState::load(&state_path)?;
    let outcomes = runner::execute_full(
        &plan,
        &config_root,
        &mut spawner,
        &mut Some(&mut state),
        &values,
        has_spec,
    )?;
    // Persist even on failure: the tasks that did succeed earlier in the plan
    // recorded themselves, and discarding that would make the next run redo
    // work that is genuinely up to date.
    state.save(&state_path)?;

    for outcome in &outcomes {
        if outcome.skipped {
            eprintln!(
                "{}: {}",
                outcome.name,
                osdk_core::i18n::tr("task.up_to_date")
            );
        }
    }

    for outcome in &outcomes {
        for tolerated in &outcome.tolerated_failures {
            eprintln!(
                "{}: task `{}` continued past a failing step: {tolerated}",
                osdk_core::i18n::tr("label.warning"),
                outcome.name
            );
        }
    }

    // Propagate the failing task's code so `osdk run` composes in a shell.
    if let Some(failed) = outcomes.iter().find(|outcome| outcome.code != 0) {
        eprintln!(
            "{}: task `{}` failed with exit code {}",
            osdk_core::i18n::tr("label.error"),
            failed.name,
            failed.code
        );
        std::process::exit(failed.code);
    }
    Ok(None)
}

/// Resolve every explicit tool dependency in a task plan before any install or
/// task command starts.
///
/// Names refer to active `[tools]` keys. Requiring declarations instead of
/// guessing from shell text keeps aliases, backend options, platform filters,
/// and version selection unambiguous.
pub(crate) fn task_tool_requests(
    app: &App,
    plan: &osdk_core::tasks::runner::Plan,
) -> Result<Vec<ToolRequest>> {
    let mut requested_by = std::collections::BTreeMap::<String, String>::new();
    for task in &plan.steps {
        for tool in &task.tools {
            requested_by
                .entry(tool.clone())
                .or_insert_with(|| task.name.clone());
        }
    }

    let mut by_backend = std::collections::BTreeMap::<String, (String, ToolRequest)>::new();
    for (tool, task) in requested_by {
        if let Some(restriction) = app.ctx.config.excluded_tools.get(&tool) {
            anyhow::bail!(
                "task `{task}` requires tool `{tool}`, but it is not available on this platform ({restriction})"
            );
        }
        let entry = app.ctx.config.tool_configs.get(&tool).ok_or_else(|| {
            anyhow!("task `{task}` requires tool `{tool}`, but it is not declared in `[tools]`")
        })?;

        let request = if let Ok(backend) = app.registry.get(&tool) {
            ToolRequest {
                backend: backend.id().to_string(),
                spec: VersionSpec::parse(entry.version()),
                options: entry.to_request_options(),
            }
        } else {
            let mut request = ToolRequest::parse(entry.version()).map_err(|error| {
                anyhow!(
                    "task `{task}` requires tool `{tool}`, whose `[tools]` value is invalid: {error}"
                )
            })?;
            app.registry.get(&request.backend).map_err(|error| {
                anyhow!(
                    "task `{task}` requires tool `{tool}`, whose `[tools]` value names an unavailable backend: {error}"
                )
            })?;
            request.options.extend(entry.to_request_options());
            request
        };
        reject_public_internal_options(&request.options)?;

        if let Some((other_tool, existing)) = by_backend.get(&request.backend) {
            if existing.spec.to_string() != request.spec.to_string()
                || existing.options != request.options
            {
                anyhow::bail!(
                    "task tool keys `{other_tool}` and `{tool}` select conflicting requests for `{}`",
                    request.backend
                );
            }
            continue;
        }
        by_backend.insert(request.backend.clone(), (tool, request));
    }
    let mut requests = by_backend
        .into_values()
        .map(|(_, request)| request)
        .collect::<Vec<_>>();
    let locked = app
        .ctx
        .config
        .project_config_path
        .as_ref()
        .and_then(|path| path.parent())
        .map(|root| root.join(crate::lockfile::LOCKFILE_NAME))
        .filter(|path| path.is_file())
        .map(|path| crate::lockfile::locked_requests(&path, app.ctx.platform))
        .transpose()?
        .flatten();
    if let Some(locked) = locked {
        for request in &mut requests {
            if let Some(exact) = locked
                .iter()
                .find(|candidate| candidate.backend == request.backend)
            {
                *request = exact.clone();
            }
        }
    }
    Ok(requests)
}

/// Validate the selected graph's tool references before automatic `[deps]`
/// materialization can make any changes.
pub(crate) fn preflight_task_tool_references(app: &App, task: &str) -> Result<()> {
    let plan = osdk_core::tasks::runner::plan(&app.ctx.config.tasks, task)?;
    task_tool_requests(app, &plan).map(|_| ())
}

/// Return only task tool requests that are not already ready on disk.
pub(crate) fn missing_task_tool_requests(
    app: &App,
    requests: Vec<ToolRequest>,
) -> Result<Vec<ToolRequest>> {
    let mut missing = Vec::new();
    for request in requests {
        if matches!(request.spec, VersionSpec::System) {
            continue;
        }
        let backend = app.registry.get(&request.backend)?;
        let effective = expand_request_alias(app, backend.as_ref(), &request)?;
        let ready = if request.backend.contains(':') {
            installed_dynamic_match(app, backend.as_ref(), &effective).is_some()
        } else {
            let installed = backend.list_installed(&app.ctx)?;
            select_installed_version(&request.backend, &effective.spec, installed).is_ok()
        };
        if !ready {
            missing.push(request);
        }
    }
    Ok(missing)
}

async fn ensure_task_tools(app: &mut App, requests: Vec<ToolRequest>) -> Result<()> {
    let missing = missing_task_tool_requests(app, requests)?;
    if missing.is_empty() {
        return Ok(());
    }
    app.ensure_project_trusted(&[osdk_core::trust::Scope::Install])?;
    println!(
        "installing task tools: {}",
        missing
            .iter()
            .map(|request| request.backend.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    // Requests loaded from the lock may carry validated internal replay
    // metadata. Config fallbacks were explicitly checked above before they
    // joined this batch, so treating the combined set as trusted replay does
    // not admit user-authored internal options.
    install_requests(app, missing, Vec::new(), true, false).await?;
    Ok(())
}

pub fn task(app: &mut App, command: crate::cli::TaskCommand) -> Result<()> {
    use crate::cli::TaskCommand;
    let set = &app.ctx.config.tasks;

    match command {
        TaskCommand::List { hidden } => {
            if set.tasks.is_empty() && set.excluded.is_empty() {
                println!("{}", osdk_core::i18n::tr("task.no_tasks"));
                return Ok(());
            }
            for (name, def) in &set.tasks {
                if def.hide && !hidden {
                    continue;
                }
                let description = def.description.clone().unwrap_or_default();
                let aliases: Vec<&str> = set
                    .aliases
                    .iter()
                    .filter(|(_, target)| *target == name)
                    .map(|(alias, _)| alias.as_str())
                    .collect();
                let alias_note = if aliases.is_empty() {
                    String::new()
                } else {
                    format!(
                        "  ({}{})",
                        osdk_core::i18n::tr("task.alias_prefix"),
                        aliases.join(", ")
                    )
                };
                // A script Windows cannot launch is listed with the reason
                // rather than omitted: silently dropping it reads as a typo at
                // the call site, and the fix (add an extension or a shebang) is
                // not guessable from an absence.
                let blocked = if def.windows_invisible && cfg!(windows) {
                    osdk_core::i18n::tr("task.windows_invisible")
                } else {
                    String::new()
                };
                println!("{name:<24} {description}{alias_note}{blocked}");
            }
            // A task hidden by its platform filter is not missing, and saying so
            // points at the `when` line instead of sending the reader to hunt
            // for a typo.
            for (name, reason) in &set.excluded {
                println!(
                    "{name:<24} ({}{reason})",
                    osdk_core::i18n::tr("task.unavailable_here")
                );
            }
        }
        TaskCommand::Info { task } => {
            let Some(name) = set.resolve(&task) else {
                if let Some(reason) = set.exclusion_reason(&task) {
                    return Err(anyhow!(
                        "task `{task}` is not available on this platform ({reason})"
                    ));
                }
                return Err(anyhow!("unknown task `{task}`"));
            };
            let def = &set.tasks[name];
            println!("{}", toml::to_string_pretty(def).unwrap_or_default());
        }
        TaskCommand::Deps { task } => {
            let mut order = set.execution_order(&task)?;
            set.apply_wait_for(&mut order);
            for (index, name) in order.iter().enumerate() {
                println!("{}. {name}", index + 1);
            }
        }
        TaskCommand::Add {
            name,
            run,
            description,
            depends,
        } => {
            let path = crate::config_edit::set_project_task(
                &app.ctx.config,
                &name,
                &run,
                description.as_deref(),
                &depends,
            )?;
            println!("added task `{name}` to {}", path.display());
        }
        TaskCommand::Rm { name } => {
            let (path, removed) = crate::config_edit::remove_project_task(&app.ctx.config, &name)?;
            if removed {
                println!("removed task `{name}` from {}", path.display());
            } else {
                // Saying "removed" for something that was never there would
                // hide a typo behind a success message.
                return Err(anyhow!("no task `{name}` in {}", path.display()));
            }
        }
        TaskCommand::Edit { name } => {
            let Some(path) = app.ctx.config.project_config_path.clone() else {
                return Err(anyhow!("no osdk project config found"));
            };
            if set.resolve(&name).is_none() {
                return Err(anyhow!("unknown task `{name}`"));
            }
            let editor = std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .unwrap_or_else(|_| {
                    if cfg!(windows) {
                        "notepad".to_string()
                    } else {
                        "vi".to_string()
                    }
                });
            let (program, arguments) = editor_command(&editor);
            let status = std::process::Command::new(program)
                .args(arguments)
                .arg(&path)
                .status()
                .map_err(|error| anyhow!("cannot launch `{editor}`: {error}"))?;
            if !status.success() {
                return Err(anyhow!("`{editor}` exited with {status}"));
            }
        }
    }
    Ok(())
}

/// `$EDITOR` may carry arguments (`code --wait`), with quotes around a part
/// that has spaces. A value that is itself a file is a plain, unquoted path.
fn editor_command(editor: &str) -> (String, Vec<String>) {
    if std::path::Path::new(editor).is_file() {
        return (editor.to_string(), Vec::new());
    }
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for character in editor.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            None if matches!(character, '"' | '\'') => {
                quote = Some(character);
                word.get_or_insert_default();
            }
            None if character.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    let mut words = words.into_iter();
    (
        words.next().unwrap_or_else(|| editor.to_string()),
        words.collect(),
    )
}

#[cfg(test)]
#[test]
fn an_editor_may_carry_arguments_and_spaces() {
    let split = |editor: &str| {
        let (program, arguments) = editor_command(editor);
        [vec![program], arguments].concat()
    };
    assert_eq!(split("vi"), ["vi"]);
    assert_eq!(split("code  --wait"), ["code", "--wait"]);
    assert_eq!(
        split(r#""C:\Program Files\Editor\ed.exe" -n 'two words' """#),
        [r"C:\Program Files\Editor\ed.exe", "-n", "two words", ""]
    );
    let temporary = tempfile::tempdir().unwrap();
    let program = temporary.path().join("my editor");
    std::fs::write(&program, "").unwrap();
    let program = program.to_string_lossy().into_owned();
    assert_eq!(split(&program), std::slice::from_ref(&program));
}

pub async fn cache(app: &App, command: crate::cli::CacheCommand) -> Result<()> {
    use crate::cli::CacheCommand;
    use osdk_core::backend::pypi::{self, UvCacheAction, UvCacheOutcome};
    match command {
        CacheCommand::Fetch {
            url,
            sha256,
            output,
        } => {
            osdk_core::backend::http::fetch_file(&app.ctx, &url, &sha256, &output).await?;
            println!("{}", output.display());
        }
        CacheCommand::Status { json } => {
            let mut report = osdk_core::cache::downloads::collect(
                &app.ctx.dirs,
                &app.ctx.config.settings.download_cache,
                true,
            )?;
            report.over_limit = report
                .max_size_bytes
                .is_some_and(|limit| report.managed_bytes > limit);
            print_download_cache_report(&report, json, true)?;
        }
        CacheCommand::Trim {
            dry_run: true,
            json,
        } => {
            let report = osdk_core::cache::downloads::collect(
                &app.ctx.dirs,
                &app.ctx.config.settings.download_cache,
                true,
            )?;
            print_download_cache_report(&report, json, true)?;
        }
        CacheCommand::Trim {
            dry_run: false,
            json,
        } => {
            let report = osdk_core::cache::downloads::collect(
                &app.ctx.dirs,
                &app.ctx.config.settings.download_cache,
                false,
            )?;
            print_download_cache_report(&report, json, false)?;
        }
        CacheCommand::Dir => {
            println!("cache_dir     = {}", app.ctx.dirs.cache.display());
            println!("downloads     = {}", app.ctx.dirs.downloads().display());
            println!("store (CAS)   = {}", app.ctx.dirs.store.display());
            println!(
                "downstream    = {}",
                osdk_core::cache::downstream_root(&app.ctx.dirs.cache).display()
            );
        }
        CacheCommand::Env => {
            for (k, v) in osdk_core::cache::describe(&app.ctx.dirs.cache) {
                println!("{k}={v}");
            }
        }
        CacheCommand::Clean => {
            use osdk_core::cache::downloads;

            let dirs = &app.ctx.dirs;
            let pip = osdk_core::cache::downstream_root(&dirs.cache).join("pip");
            downloads::validate_disposable_directory(dirs, &dirs.downloads())?;
            pypi::validate_cache(&app.ctx)?;
            downloads::validate_disposable_directory(dirs, &pip)?;
            let pip_warned = pip.is_dir();
            if pip_warned {
                eprintln!("{}", t!("warn.pip_cache_in_use", path = pip.display()));
            }
            if !app.prompt.confirm(&t!("prompt.cache_clean"))? {
                println!("{}", t!("msg.cancelled"));
                return Ok(());
            }
            downloads::clean(dirs)
                .map_err(|error| cache_clean_error("err.cache_clean_downloads", error))?;
            pypi::maintain_cache(&app.ctx, UvCacheAction::Clean)
                .map_err(|error| cache_clean_error("err.cache_clean_uv", error))?;
            downloads::validate_disposable_directory(dirs, &pip)
                .map_err(|error| cache_clean_error("err.cache_clean_pip", error))?;
            // pip can create its cache while uv is waiting for an install.
            if !pip_warned && pip.is_dir() {
                eprintln!("{}", t!("warn.pip_cache_in_use", path = pip.display()));
            }
            remove_cache_directory(&pip).context(t!("err.cache_clean_pip"))?;
            println!("{}", t!("msg.cache_cleared"));
        }
        CacheCommand::Prune => match pypi::maintain_cache(&app.ctx, UvCacheAction::Prune)? {
            UvCacheOutcome::Empty => println!("{}", t!("msg.uv_cache_empty")),
            UvCacheOutcome::PruneUnavailable => {
                println!("{}", t!("msg.uv_cache_prune_unavailable"));
            }
            UvCacheOutcome::Native | UvCacheOutcome::LockedFallback => {}
        },
    }
    Ok(())
}

fn cache_clean_error(stage: &str, error: osdk_core::Error) -> anyhow::Error {
    // Render the localized cause here. The top-level diagnostic prefers a core
    // error over its anyhow contexts, which would hide the completed stages.
    anyhow!(error.localized()).context(t!(stage))
}

fn remove_cache_directory(directory: &std::path::Path) -> Result<()> {
    match std::fs::remove_dir_all(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {}", directory.display())),
    }
}

fn print_download_cache_report(
    report: &osdk_core::cache::downloads::Report,
    json: bool,
    preview: bool,
) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        println!(
            "download copies: {} logical bytes; unregistered: {} bytes",
            report.managed_bytes, report.unmanaged_bytes
        );
        println!(
            "completed: {} bytes; retries: {} bytes ({} bytes recently protected)",
            report.completed_bytes, report.retry_bytes, report.protected_retry_bytes
        );
        let limit = report
            .max_size_bytes
            .map_or_else(|| "unlimited".to_string(), |value| value.to_string());
        println!(
            "policy: max_size_bytes={limit}, max_age_secs={}",
            report.max_age_secs
        );
        println!(
            "{} {} entries ({} logical bytes); busy={}, over_limit={}, unsafe={}",
            if preview { "would remove" } else { "removed" },
            if preview {
                report.selected_entries
            } else {
                report.removed_entries
            },
            report.selected_bytes,
            report.busy,
            report.over_limit,
            report.skipped_unsafe
        );
        let allocated = report
            .allocated_bytes
            .map_or_else(|| "unknown".to_string(), |value| value.to_string());
        let reclaimable = report
            .reclaimable_bytes_upper_bound
            .map_or_else(|| "unknown".to_string(), |value| value.to_string());
        println!("allocated bytes: {allocated}; reclaimable upper estimate: {reclaimable} (hardlink/reflink sharing may reduce this)");
        println!(
            "CAS, installed SDKs/models, remote metadata and native package caches are excluded."
        );
    }
    Ok(())
}

/// The effective value of one setting, as osdk resolved it.
///
/// Read from the resolved config rather than re-parsed from the file so `get`
/// answers "what will osdk do" instead of "what does the file happen to say" --
/// the two differ whenever a default applies or an env var overrides.
pub(crate) fn resolved_setting(app: &App, key: &str) -> Option<String> {
    // Registry lists live in their own top-level table, so they are not
    // reachable from `Settings`. They still have to be readable under the key
    // `config set` accepts: a key that writes but then reports "unknown
    // setting" on read is the drift `every_writable_setting_can_also_be_read_back`
    // exists to catch, and it caught exactly this.
    if let Some(rendered) = registry_setting_display(app.ctx.config.registries(), key) {
        return Some(rendered);
    }
    if let Some(rendered) = sources_setting_display(&app.ctx.config.sources, key) {
        return Some(rendered);
    }
    setting_display(&app.ctx.config.settings, key)
}

/// Render a `sources.*` key, or `None` if the key is not one.
///
/// Like the registry lists, sources live in their own top-level table and are not
/// reachable from `Settings`.
pub(crate) fn sources_setting_display(
    sources: &osdk_core::config::SourcesConfig,
    key: &str,
) -> Option<String> {
    match key {
        "sources.probe_timeout_ms" => Some(sources.probe_timeout_ms.to_string()),
        "sources.model_probe_timeout_ms" => Some(sources.model_probe_timeout_ms.to_string()),
        "sources.model_download_attempts" => Some(sources.model_download_attempts.to_string()),
        "sources.model_download_retry_base_ms" => {
            Some(sources.model_download_retry_base_ms.to_string())
        }
        "sources.model_jobs" => Some(sources.model_jobs.to_string()),
        "sources.model_read_timeout_ms" => Some(sources.model_read_timeout_ms.to_string()),
        _ => None,
    }
}

/// Render a `registries.*` key, or `None` if the key is not one.
///
/// An empty list prints as `default` rather than as nothing, because the two
/// mean different things: no configured candidates means osdk uses its built-in
/// public default, which is not the same as having configured an empty set.
pub(crate) fn registry_setting_display(
    registries: &osdk_core::config::RegistriesConfig,
    key: &str,
) -> Option<String> {
    let urls = match key {
        "registries.python.urls" => &registries.python.urls,
        "registries.npm.urls" => &registries.npm.urls,
        _ => return None,
    };
    Some(if urls.is_empty() {
        "default".to_string()
    } else {
        urls.join(", ")
    })
}

/// Render one setting from a resolved [`Settings`].
pub(crate) fn setting_display(s: &osdk_core::config::Settings, key: &str) -> Option<String> {
    Some(match key {
        "jobs" => s.jobs.to_string(),
        "offline" => s.offline.to_string(),
        "download_cache.max_size_bytes" => s.download_cache.max_size_bytes.to_string(),
        "download_cache.max_age_secs" => s.download_cache.max_age_secs.to_string(),
        "yes" => s.yes.to_string(),
        "verify_signatures" => s.verify_signatures.to_string(),
        "require_checksums" => s.require_checksums.to_string(),
        "attestations" => s.attestations.to_string(),
        "prerelease" => s.prerelease.to_string(),
        "link_mode" => s.link_mode.to_string(),
        "lang" => s.lang.clone().unwrap_or_else(|| "auto".to_string()),
        "shims.include" => s.shims.include.join(", "),
        "shims.exclude" => s.shims.exclude.join(", "),
        "shims.expose" => s.shims.expose.join(", "),
        "override_tools_env" => s.override_tools_env.to_string(),
        // Per-tool keys read back the same shape `config set` accepts, so a value
        // just written is visible under the key the user typed rather than only
        // inside the TOML.
        other => {
            if let Some(rendered) = tool_shim_display(s, other) {
                return Some(rendered);
            }
            return tool_override_display(s, other);
        }
    })
}

/// Render `<tool>.override_env`, or None if the key is not that shape.
pub(crate) fn tool_override_display(s: &osdk_core::config::Settings, key: &str) -> Option<String> {
    // The shims. prefix belongs to tool_shim_display, never to a tool id here.
    if key.starts_with("shims.") {
        return None;
    }
    let (tool, field) = key.rsplit_once('.')?;
    if field != "override_env" || tool.is_empty() {
        return None;
    }
    Some(
        s.tools
            .get(tool)
            .map(|entry| entry.override_env)
            .unwrap_or(false)
            .to_string(),
    )
}

/// Render `shims.<tool>.{include,exclude,expose}`, or `None` if not that shape.
///
/// An unset field prints as `inherit` rather than as an empty list: the two mean
/// different things here -- inheriting the global list, versus overriding it with
/// nothing -- and showing both as blank would hide which one is in effect.
pub(crate) fn tool_shim_display(s: &osdk_core::config::Settings, key: &str) -> Option<String> {
    let rest = key.strip_prefix("shims.")?;
    let (tool, field) = rest.rsplit_once('.')?;
    let overrides = s.shims.tools.get(tool);
    let list = match field {
        "include" => overrides.and_then(|tool| tool.include.as_ref()),
        "exclude" => overrides.and_then(|tool| tool.exclude.as_ref()),
        "expose" => overrides.and_then(|tool| tool.expose.as_ref()),
        _ => return None,
    };
    Some(match list {
        Some(values) => values.join(", "),
        None => "inherit".to_string(),
    })
}

/// Error text listing the settings that can be read or written.
pub(crate) fn unknown_setting(key: &str) -> anyhow::Error {
    let known: Vec<&str> = crate::config_edit::SETTINGS
        .iter()
        .map(|setting| setting.key)
        .collect();
    // Mention the per-tool shim keys too: they are not in the static table
    // because they carry a tool id, and a user who mistyped one would otherwise
    // see a list that does not contain the shape they were reaching for.
    anyhow!(
        "unknown setting `{key}`; known settings: {}; per-tool shim lists: \
         shims.<tool>.{{include|exclude|expose}}",
        known.join(", ")
    )
}

pub fn config(app: &App, command: ConfigCommand) -> Result<()> {
    match command {
        ConfigCommand::Path => {
            println!("config dir:  {}", app.ctx.dirs.config.display());
            println!("config file: {}", app.ctx.dirs.user_config_file().display());
            if let Some(p) = &app.ctx.config.project_config_path {
                println!("project:     {}", p.display());
            }
        }
        ConfigCommand::List => {
            let s = &app.ctx.config.settings;
            println!("data_dir     = {}", app.ctx.dirs.data.display());
            println!("store_dir    = {}", app.ctx.dirs.store.display());
            println!("install_dir  = {}", app.ctx.dirs.installs.display());
            println!("cache_dir    = {}", app.ctx.dirs.cache.display());
            println!("link_mode    = {}", s.link_mode);
            println!("jobs         = {}", s.jobs);
            println!("offline      = {}", s.offline);
            println!("verify_signatures = {}", s.verify_signatures);
            println!("require_checksums = {}", s.require_checksums);
            println!("attestations = {}", s.attestations);
            println!("prerelease  = {}", s.prerelease);
            println!(
                "shims.include = {}",
                if s.shims.include.is_empty() {
                    "all".to_string()
                } else {
                    s.shims.include.join(", ")
                }
            );
            println!(
                "shims.exclude = {}",
                if s.shims.exclude.is_empty() {
                    "none".to_string()
                } else {
                    s.shims.exclude.join(", ")
                }
            );
            println!(
                "python_catalog = {}",
                s.python_catalog_url().as_deref().unwrap_or("built-in")
            );
            println!("selection    = {:?}", app.ctx.config.sources.selection);
            let npm_registries = &app.ctx.config.registries().npm;
            println!(
                "registries.npm.urls = {}",
                if npm_registries.urls.is_empty() {
                    "built-in (npmjs + npmmirror)".to_string()
                } else {
                    npm_registries.urls.join(", ")
                }
            );
            println!(
                "registries.npm.probe_timeout_ms = {}",
                npm_registries.probe_timeout_ms
            );
            for provider in [
                osdk_core::model::ProviderId::HuggingFace,
                osdk_core::model::ProviderId::ModelScope,
            ] {
                if let Some(config) = app.ctx.config.tool_sources(provider.as_str()) {
                    println!(
                        "model_env.{} = {}{}",
                        provider,
                        config.env,
                        if config.env_force { " (force)" } else { "" }
                    );
                }
            }
            if !app.ctx.config.tools.is_empty() {
                println!("tools:");
                for (k, v) in &app.ctx.config.tools {
                    println!("  {k} = {v}");
                }
            }
            if !app.ctx.config.tool_aliases.is_empty() {
                println!("alias.tools:");
                for (tool, aliases) in &app.ctx.config.tool_aliases {
                    for (name, version) in aliases {
                        println!("  {tool} {name} = {version}");
                    }
                }
            }
        }
        ConfigCommand::Get { key, global } => {
            if global {
                // The global value on its own, not the merged result: with `-g`
                // the question is what the user config holds.
                let user = osdk_core::config::Config::load_user(&app.ctx.dirs.user_config_file())?;
                let value = sources_setting_display(&user.sources, &key)
                    .or_else(|| setting_display(&user.settings, &key))
                    .ok_or_else(|| unknown_setting(&key))?;
                println!("{value}");
            } else {
                let value = resolved_setting(app, &key).ok_or_else(|| unknown_setting(&key))?;
                println!("{value}");
            }
        }
        ConfigCommand::Set { key, value, global } => {
            // `resolve_setting` also accepts the per-tool shim keys, which are
            // not in the static table because they carry a tool id.
            let setting = crate::config_edit::resolve_setting(&key)?;
            let scope = setting_scope(global);
            let path = crate::config_edit::set_setting(&app.ctx, &setting, &value, scope)?;
            // Re-read from disk: printing the argument back would claim success
            // even if the value landed somewhere the loader ignores.
            let written = osdk_core::config::Config::load_user(&path)?;
            // Read back through the same resolvers `config get` uses, so a key
            // written into `[sources]` or `[registries]` is confirmed where the
            // loader actually reads it rather than echoing the argument.
            let effective = sources_setting_display(&written.sources, &key)
                .or_else(|| setting_display(&written.settings, &key))
                .unwrap_or_else(|| value.clone());
            println!("set {key} = {effective} in {}", path.display());
            offer_trust_after_set(app, &path, scope)?;
        }
        ConfigCommand::Unset { key, global } => {
            let setting = crate::config_edit::resolve_setting(&key)?;
            let scope = setting_scope(global);
            match crate::config_edit::unset_setting(&app.ctx, &setting, scope)? {
                Some(path) => {
                    println!("unset {key} in {}", path.display());
                    // Removing a key rewrites the file, so a config that stays
                    // trust-required now hashes differently and has lost its
                    // trust record.
                    offer_trust_after_set(app, &path, scope)?;
                }
                None => {
                    let path = crate::config_edit::setting_scope_path(&app.ctx, scope)?;
                    println!("{key} was not set in {}", path.display());
                }
            }
        }
        ConfigCommand::Migrate { dry_run, global } => {
            let scope = setting_scope(global);
            let (path, migrations) = crate::config_edit::migrate_config(&app.ctx, scope, dry_run)?;
            if migrations.is_empty() {
                println!(
                    "configuration already uses the canonical layout: {}",
                    path.display()
                );
            } else {
                let action = if dry_run { "would migrate" } else { "migrated" };
                println!("{action} configuration: {}", path.display());
                for migration in migrations {
                    println!("  [{}] -> [{}]", migration.from, migration.to);
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn setting_scope(global: bool) -> crate::config_edit::SettingScope {
    if global {
        crate::config_edit::SettingScope::Global
    } else {
        crate::config_edit::SettingScope::Project
    }
}

/// Offer to trust a project config that the user just made trust-required.
///
/// Writing a setting into a project `osdk.toml` takes it past the
/// `[tools]`/`[alias.tools]` whitelist, so every later command in that directory
/// would be refused until it is trusted. Asking at the point of writing keeps
/// the gate meaningful -- it exists to catch configs that arrived with someone
/// else's repository, not the line the user just typed -- while not leaving
/// them to discover the refusal on an unrelated command later.
///
/// Declining is a real answer: the setting stays written but untrusted, which
/// is what someone preparing a config for a teammate to review would want.
pub(crate) fn offer_trust_after_set(
    app: &App,
    path: &std::path::Path,
    scope: crate::config_edit::SettingScope,
) -> Result<()> {
    if scope != crate::config_edit::SettingScope::Project {
        return Ok(());
    }
    if !osdk_core::trust::requires_trust(path)? {
        return Ok(());
    }
    // Trust is content-bound, so a config that is still trusted after this edit
    // needs no new record and no prompt.
    if osdk_core::trust::is_trusted(
        &app.ctx.dirs.config,
        path,
        std::env::var_os("OSDK_TRUSTED_CONFIG_PATHS").as_ref(),
    )? {
        return Ok(());
    }
    let question = t!("prompt.trust_after_set", path = path.display());
    // A non-interactive session cannot answer, and `confirm` reports that as an
    // error. The write already succeeded, so failing the command here would
    // report failure for work that was done; treat "could not ask" exactly like
    // "declined" and say what is still needed.
    match app.prompt.confirm(&question) {
        Ok(true) => {}
        Ok(false) | Err(_) => {
            println!(
                "{}",
                t!("msg.trust_declined_after_set", path = path.display())
            );
            return Ok(());
        }
    }
    let record = osdk_core::trust::trust(&app.ctx.dirs.config, path)?;
    println!(
        "{}",
        t!(
            "msg.config_trusted",
            path = record.path.display(),
            hash = record.hash
        )
    );
    Ok(())
}

pub fn trust(
    app: &App,
    path: Option<std::path::PathBuf>,
    command: Option<TrustCommand>,
) -> Result<()> {
    if matches!(command, Some(TrustCommand::List)) {
        for (record, state) in osdk_core::trust::list_with_state(&app.ctx.dirs.config)? {
            println!(
                "{}  {}  {}",
                osdk_core::i18n::tr(state.label_key()),
                record.hash,
                record.path.display()
            );
        }
        return Ok(());
    }

    if let Some(TrustCommand::Prune { dry_run }) = command {
        // Print before removing, and print the same list in both modes, so
        // `--dry-run` is a genuine preview of what the real run does rather than
        // a separately computed guess.
        let candidates: Vec<_> = osdk_core::trust::list_with_state(&app.ctx.dirs.config)?
            .into_iter()
            .filter(|(_, state)| state.is_prunable())
            .collect();
        if candidates.is_empty() {
            println!("{}", t!("msg.trust_prune_nothing"));
            return Ok(());
        }
        for (record, _) in &candidates {
            println!("  {}", record.path.display());
        }
        if dry_run {
            println!(
                "{}",
                t!("msg.trust_prune_dry_run", count = candidates.len())
            );
            return Ok(());
        }
        let removed = osdk_core::trust::prune(&app.ctx.dirs.config)?;
        println!("{}", t!("msg.trust_pruned", count = removed.len()));
        return Ok(());
    }

    let cwd = std::env::current_dir()?;
    let config = osdk_core::trust::resolve_config(path.as_deref(), &cwd)?;
    let question = t!("prompt.trust_config", path = config.display());
    if !app.prompt.confirm(&question)? {
        println!("{}", t!("msg.cancelled"));
        return Ok(());
    }
    let record = osdk_core::trust::trust(&app.ctx.dirs.config, &config)?;
    println!(
        "{}",
        t!(
            "msg.config_trusted",
            path = record.path.display(),
            hash = record.hash
        )
    );
    Ok(())
}

pub fn untrust(app: &App, path: Option<std::path::PathBuf>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let config = osdk_core::trust::resolve_config(path.as_deref(), &cwd)?;
    if osdk_core::trust::untrust(&app.ctx.dirs.config, &config)? {
        println!("{}", t!("msg.config_untrusted", path = config.display()));
    } else {
        println!(
            "{}",
            t!("msg.config_was_not_trusted", path = config.display())
        );
    }
    Ok(())
}

/// Preview, explicit prune and automatic cleanup must protect the same manifests.
fn with_store_roots<T>(
    app: &App,
    operation: impl FnOnce(&Cas, &[&std::path::Path]) -> osdk_core::error::Result<T>,
) -> Result<T> {
    let dirs = &app.ctx.dirs;
    Ok(operation(
        &app.ctx.cas,
        &[&dirs.installs, &dirs.models(), &dirs.skills()],
    )?)
}

pub(super) fn gc_store(app: &App) -> Result<(usize, u64)> {
    with_store_roots(app, Cas::gc_roots)
}

pub fn prune(app: &App, dry_run: bool) -> Result<()> {
    if dry_run {
        const LIMIT: usize = 20;
        let mut candidates = with_store_roots(app, Cas::gc_candidates)?;
        let bytes: u64 = candidates.iter().map(|object| object.bytes).sum();
        candidates.sort_unstable_by(|a, b| a.hash.cmp(&b.hash));
        println!(
            "{}",
            t!("msg.prune_dry_run", count = candidates.len(), bytes = bytes)
        );
        for object in candidates.iter().take(LIMIT) {
            println!("  {}  {} B", object.hash, object.bytes);
        }
        if candidates.len() > LIMIT {
            println!("{}", t!("msg.prune_more", count = candidates.len() - LIMIT));
        }
        return Ok(());
    }
    if !app.prompt.confirm(&t!("prompt.prune"))? {
        println!("{}", t!("msg.cancelled"));
        return Ok(());
    }
    let (removed, bytes) = gc_store(app)?;
    println!(
        "{}",
        t!("msg.pruned", count = removed, size = human_bytes(bytes))
    );
    Ok(())
}

pub fn doctor(app: &App, verify: bool, tool: Option<String>) -> Result<()> {
    use osdk_core::store::link::same_filesystem;
    println!("{}", t!("doctor.title"));
    println!("  platform     : {}", app.ctx.platform);
    println!("  data_dir     : {}", app.ctx.dirs.data.display());
    println!("  store_dir    : {}", app.ctx.dirs.store.display());
    println!("  install_dir  : {}", app.ctx.dirs.installs.display());
    let same = same_filesystem(&app.ctx.dirs.store, &app.ctx.dirs.installs);
    println!(
        "  store/install same filesystem: {} ({})",
        same,
        if same {
            t!("doctor.same_fs_ok")
        } else {
            t!("doctor.same_fs_no")
        }
    );
    let shims = app.ctx.dirs.shims();
    let on_path = std::env::var("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d == shims))
        .unwrap_or(false);
    println!(
        "  shims dir    : {} (on PATH: {})",
        shims.display(),
        on_path
    );
    println!("  backends     : {}", app.registry.ids().join(", "));
    doctor_proxy_section();
    super::npm_migration::doctor_node_globals(app, verify)?;
    // Global install-script diagnosis is advisory: a broken package or an
    // unreadable receipt must not hide the rest of the doctor output.
    if let Err(error) = super::npm_migration::doctor_global_scripts(app) {
        println!(
            "  {}",
            t!("doctor.global_scripts_failed", error = format!("{error:#}"))
        );
    }
    if verify {
        doctor_verify(app, tool.as_deref())?;
    }
    Ok(())
}

/// Report the proxy situation.
///
/// This is diagnosis, not adoption: osdk's reqwest client reads proxy settings
/// only from `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`, never from the Windows
/// desktop (WinINET) proxy. A user who enabled the latter has a working browser
/// and a tool that times out, so when the two disagree we say so and point at the
/// exact variable to set. Credentials embedded in a proxy URL are redacted.
pub(crate) fn doctor_proxy_section() {
    let env = crate::proxy_diag::env_proxy();
    let windows = crate::proxy_diag::windows_proxy_settings();
    match crate::proxy_diag::advise(&env, windows.as_ref()) {
        crate::proxy_diag::ProxyAdvice::EnvConfigured { vars } => {
            println!(
                "  proxy        : {} ({})",
                t!("doctor.proxy_env"),
                vars.join(", ")
            );
        }
        crate::proxy_diag::ProxyAdvice::WindowsSystemProxyIgnored { server, pac } => {
            let mut detail = Vec::new();
            if let Some(server) = server {
                detail.push(crate::proxy_diag::redact_proxy(&server));
            }
            if pac {
                detail.push("PAC".to_string());
            }
            println!(
                "  proxy        : {} ({})",
                t!("doctor.proxy_win_ignored"),
                detail.join(", ")
            );
            println!("                {}", t!("doctor.proxy_hint"));
        }
        crate::proxy_diag::ProxyAdvice::NoneConfigured => {
            println!("  proxy        : {}", t!("doctor.proxy_none"));
        }
    }
}

/// Check each manifest against its installation, then verify the listed files.
///
/// Downloads are verified on the way in, but nothing looked at the bytes again
/// afterwards, so a tool that rewrites itself in place, a manual edit or a
/// half-restored backup left osdk reporting the version it installed while a
/// different one actually ran. Reads every file, so it sits behind
/// `--verify` rather than in the default diagnostics.
pub(crate) fn doctor_verify(app: &App, only: Option<&str>) -> Result<()> {
    println!("{}", t!("doctor.verify_title"));
    let mut checked = 0usize;
    let mut drifted: Vec<(String, String, Vec<osdk_core::store::manifest::Drift>)> = Vec::new();
    let mut unverifiable: Vec<String> = Vec::new();

    // Reading every file of every SDK takes minutes, so honour a request
    // to check just the tool the user actually suspects.
    let backends = match only {
        Some(tool) => vec![app.registry.get(tool)?],
        None => all_display_backends(app)?,
    };
    let dynamic = if backends
        .iter()
        .any(|backend| osdk_core::tool::ToolId::parse(backend.id()).is_ok_and(|id| id.is_dynamic()))
    {
        osdk_core::inventory::scan_installs(
            &app.ctx.dirs.installs,
            &osdk_core::inventory::ScanOptions::default(),
        )?
    } else {
        osdk_core::inventory::ScanReport::default()
    };
    for backend in backends {
        let roots = if osdk_core::tool::ToolId::parse(backend.id())?.is_dynamic() {
            dynamic
                .installs
                .iter()
                .filter(|install| install.manifest.identity.tool == backend.id())
                .filter(|install| install.install_root.join(".osdk-complete").is_file())
                .map(|install| {
                    install.revalidate()?;
                    Ok((
                        install.manifest.identity.version.clone(),
                        install.install_root.clone(),
                        Some(install.manifest.identity.clone()),
                    ))
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            backend
                .list_installed(&app.ctx)?
                .into_iter()
                .map(|version| {
                    let root = app.ctx.dirs.install_path(backend.id(), &version);
                    (version, root, None)
                })
                .collect()
        };
        for (version, root, identity) in roots {
            let label = format!("{}@{}", backend.id(), version);
            // An install predating the manifest, or one whose manifest was
            // itself removed, cannot be checked. Say so instead of passing it.
            let manifest = match osdk_core::pipeline::InstallRecord::load(&root) {
                Ok(manifest) => manifest,
                Err(_) => {
                    unverifiable.push(label);
                    continue;
                }
            };
            checked += 1;
            // A large SDK takes tens of seconds on its own, so name it before
            // reading it rather than leaving the terminal silent for minutes.
            print!("    {label} ... ");
            let _ = std::io::Write::flush(&mut std::io::stdout());
            let mut drift = manifest.verify_install_in_store(
                &root,
                backend.id(),
                &version,
                backend.aliases(),
                Some(&app.ctx.cas),
            )?;
            // Do not interpret a changed receipt as a zip cache location.
            if !drift
                .iter()
                .any(|item| item.path == osdk_core::pipeline::ARTIFACT_RECEIPT_FILE)
            {
                // The manifest hashed what was extracted, so a zip symlink that an
                // older osdk wrote out as a plain file matches it. Only the
                // archive can tell.
                let locator = identity
                    .map(|identity| osdk_core::dirs::InstallLocator::new(&app.ctx.dirs, identity))
                    .transpose()?;
                for path in osdk_core::pipeline::zip_link_stubs_in(
                    &app.ctx.dirs,
                    &root,
                    locator.as_ref(),
                    backend.id(),
                    &version,
                )? {
                    drift.push(osdk_core::store::manifest::Drift {
                        path,
                        kind: osdk_core::store::manifest::DriftKind::LinkExtractedAsFile,
                    });
                }
            }
            println!(
                "{}",
                if drift.is_empty() {
                    t!("doctor.verify_item_ok")
                } else {
                    t!("doctor.verify_item_drift", count = drift.len())
                }
            );
            if !drift.is_empty() {
                drifted.push((label, root.display().to_string(), drift));
            }
        }
    }

    for (label, root, drift) in &drifted {
        println!("  {label} : {}", t!("doctor.verify_drifted"));
        println!("    {root}");
        // Cap the per-install listing: a rewritten NDK would otherwise bury
        // every other finding under thousands of lines.
        for item in drift.iter().take(10) {
            println!("      {item}");
        }
        if drift.len() > 10 {
            println!(
                "      {}",
                t!("doctor.verify_more", count = drift.len() - 10)
            );
        }
    }
    for label in &unverifiable {
        println!("  {label} : {}", t!("doctor.verify_no_manifest"));
    }

    println!(
        "  {}",
        t!(
            "doctor.verify_summary",
            checked = checked,
            drifted = drifted.len()
        )
    );
    if !drifted.is_empty() {
        // Name the exact command, since the fix is not discoverable: a plain
        // reinstall skips anything already present.
        println!("  {}", t!("doctor.verify_hint"));
        for (label, _, _) in &drifted {
            println!("    osdk install --force {label}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use osdk_core::activate::MissingTool;

    #[test]
    fn only_a_tool_the_task_declares_is_required() {
        let missing = |tool: &str| MissingTool {
            tool: tool.into(),
            spec: "1".into(),
        };
        let request = |backend: &str| ToolRequest {
            backend: backend.into(),
            spec: VersionSpec::parse("1"),
            options: Default::default(),
        };
        let absent = [missing("conda:lz4-c"), missing("java")];

        assert_eq!(first_required_missing(&absent, &[request("node")]), None);
        assert_eq!(first_required_missing(&absent, &[]), None);
        assert_eq!(
            first_required_missing(&absent, &[request("node"), request("java")]),
            Some(&absent[1])
        );
        assert_eq!(
            first_required_missing(&absent, &[request("conda:lz4-c")]),
            Some(&absent[0])
        );
    }

    fn task_vars() -> std::collections::BTreeMap<String, String> {
        std::collections::BTreeMap::from([("CARGO_HOME".to_string(), "/managed/cargo".to_string())])
    }

    #[test]
    fn captures_an_explicit_cargo_home_before_the_task_overrides_it() {
        let mut vars = task_vars();
        capture_original_cargo_home(
            &mut vars,
            Some(std::ffi::OsString::from("/company/cargo")),
            false,
        );
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME"], "/company/cargo");
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME_PRESENT"], "1");
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME_SET"], "1");
        assert_eq!(vars["CARGO_HOME"], "/managed/cargo");
    }

    #[test]
    fn an_unset_cargo_home_is_recorded_as_absent() {
        let mut vars = task_vars();
        capture_original_cargo_home(&mut vars, None, false);
        assert!(!vars.contains_key("OSDK_ORIG_CARGO_HOME"));
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME_PRESENT"], "0");
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME_SET"], "1");
    }

    #[test]
    fn a_caller_that_already_had_the_managed_home_keeps_it_as_the_original() {
        // CI: the Action exports CARGO_HOME at osdk's home before the task runs.
        // That is the caller's effective home, and `prepare` wrote the selection
        // there, so the helper must keep reading it rather than fall back to
        // `~/.cargo`.
        let mut vars = task_vars();
        capture_original_cargo_home(
            &mut vars,
            Some(std::ffi::OsString::from("/managed/cargo")),
            false,
        );
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME"], "/managed/cargo");
        assert_eq!(vars["OSDK_ORIG_CARGO_HOME_PRESENT"], "1");
    }

    #[test]
    fn an_active_hook_snapshot_is_kept() {
        let mut vars = task_vars();
        capture_original_cargo_home(
            &mut vars,
            Some(std::ffi::OsString::from("/company/cargo")),
            true,
        );
        assert!(!vars.contains_key("OSDK_ORIG_CARGO_HOME_SET"));
        assert_eq!(vars["CARGO_HOME"], "/managed/cargo");
    }
}
