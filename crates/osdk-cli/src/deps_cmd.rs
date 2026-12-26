//! `osdk deps` command implementation.
//!
//! The split from `install` is the whole point: `install` brings *tools* into
//! osdk's isolated directories, while this brings a project's *own* dependency
//! closure into the project using the project's own package manager. osdk
//! contributes the parts it is better placed to own -- picking the installer,
//! deciding frozen vs not, registry policy, reading the result back, recording
//! the identity -- and leaves resolution and installation to the native tool.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context};
use osdk_core::deps::workspace::{
    NativeLockOwner, NativeLockQuery, NativeLockStatus, CARGO_LOCKFILE_ENV,
};
use osdk_core::deps::{
    self, state, DepsProviderSchema, DetectedProject, InstallerChoice, ProviderConfig, RunPlan,
    ToolRole,
};
use osdk_core::version::{ToolRequest, ToolVersion};

use crate::App;

/// Flags from the CLI, resolved once.
pub struct DepsOptions {
    pub providers: Vec<String>,
    pub list: bool,
    /// With `list`, widen it to every sub-project from `[deps].roots`.
    ///
    /// An operand-free materialization covers every declared root. Supplying a
    /// provider name narrows it to the nearest root; rooted ids are exact.
    pub list_all: bool,
    pub dry_run: bool,
    pub force: bool,
    pub explain: bool,
    pub skip: Vec<String>,
    /// Path patterns restricting which sub-projects take part.
    ///
    /// Orthogonal to `providers`, which selects by kind: `--filter 'apps/*'` means
    /// "every declared sub-project under apps/", whatever package manager each uses.
    /// Empty means no restriction.
    pub filter: Vec<String>,
    pub no_install_tools: bool,
    pub frozen: bool,
    pub verify: bool,
    /// Restrict the run to providers that opted into automatic materialization.
    ///
    /// Set only by [\materialize_auto\]. An explicit \osdk deps\ ignores \uto    /// entirely: asking for it by name is itself the opt-in.
    pub auto_only: bool,
}

/// One provider ready to be reported on or run.
struct Resolved {
    /// `None` for a custom provider: not having a built-in schema is precisely
    /// what makes one custom, so this is the distinction rather than an error.
    schema: Option<&'static DepsProviderSchema>,
    /// Set when this came from a `[deps].roots` pattern: the addressable id
    /// (`//apps/api:uv`) and the pattern that produced it. Reported so `--list`
    /// says where a sub-project came from instead of printing the same bare
    /// provider name once per package.
    rooted: Option<(String, String)>,
    project: DetectedProject,
    choice: InstallerChoice,
    config: ProviderConfig,
    plan: RunPlan,
    /// `plan.env` before package-source selection injected into it.
    ///
    /// Execution decides sources again from this, not from `plan.env`: the
    /// planning-time injection is osdk's own, and re-reading it as an explicit
    /// registry variable made `--explain` report "invocation priority" for it.
    declared_env: BTreeMap<String, String>,
    decision: state::Decision,
    unit: Option<deps::workspace::WorkspaceUnit>,
    native_lock: Option<NativeLockOwner>,
    lock_path: PathBuf,
    /// Lockfiles of other installers inside the shared workspace's members,
    /// which the shared installation ignores. Shown under `--explain`.
    notes: Vec<String>,
}

pub async fn deps(app: &mut App, options: DepsOptions) -> anyhow::Result<()> {
    let cwd = std::env::current_dir()
        .context("getting current dir")?
        .canonicalize()
        .context("canonicalizing dependency cwd")?;
    let Some(config_path) = app.ctx.config.project_config_path.clone() else {
        report_undeclared(&cwd, &app.ctx.config.deps.disable)?;
        return Ok(());
    };
    let rel_base = app
        .ctx
        .config
        .project
        .as_ref()
        .filter(|p| p.is_external())
        .map(|p| p.root.as_path());
    let leaf_config = config_path;
    let config_path = osdk_core::config::inheritance::deps_anchor(&leaf_config, rel_base)?;
    let anchor_is_leaf = dunce::canonicalize(&leaf_config)? == dunce::canonicalize(&config_path)?;
    // Only the external leaf uses the bound project as its relative base.
    // An inherited catalog belongs to the ancestor that declared it, just as
    // it does for local projects, including that ancestor's own extends chain.
    let root = if anchor_is_leaf {
        app.ctx
            .config
            .project_root
            .as_deref()
            .unwrap_or_else(|| config_path.parent().unwrap_or(&cwd))
            .to_path_buf()
    } else {
        config_path.parent().unwrap_or(&cwd).to_path_buf()
    };
    let anchor_rel_base = if anchor_is_leaf { rel_base } else { None };
    let deps_config = osdk_core::config::inheritance::deps_file(&config_path, anchor_rel_base)?;
    let deps_config = if deps_config.providers.is_empty() && deps_config.projects.is_empty() {
        app.ctx.config.deps.clone()
    } else {
        deps_config
    };
    if deps_config.providers.is_empty() && deps_config.projects.is_empty() {
        report_undeclared(&cwd, &deps_config.disable)?;
        return Ok(());
    }
    // Local dependency units keep their own locks. External units must stay
    // in the selected bundle and validate its one-manifest-per-provider limit.
    let external_lock = app
        .ctx
        .config
        .project
        .as_ref()
        .filter(|project| project.is_external())
        .map(|project| project.lock_path.clone());
    let mut entries = deps::catalog::catalog(&root, &config_path, &deps_config)?;
    let mut tool_evidence: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for entry in &mut entries {
        let mut effective = app.config_for_project(
            entry
                .config
                .project_config
                .as_deref()
                .unwrap_or(&config_path),
        )?;
        if let Some(registries) = &entry.config.registries {
            effective.sources.registries = registries.clone();
        }
        entry.config.registries = Some(effective.registries().clone());
        // Resolve only the tools this provider can execute. Native files for
        // unrelated ecosystems must not make an explicit deps provider fail.
        let ids: Vec<String> = match deps::provider_schema(&entry.project.provider) {
            Some(schema) => schema
                .required_tools
                .iter()
                .map(|tool| tool.id.to_string())
                .chain(std::iter::once(schema.id.to_string()))
                .collect(),
            None => entry.config.project_tools.keys().cloned().collect(),
        };
        for id in &ids {
            if let Ok(backend) = app.registry.get(id) {
                let selection = osdk_core::version::resolver::resolve_selection_declared(
                    id,
                    &entry.project.root,
                    &effective,
                    backend.idiomatic_files(),
                )?;
                tool_evidence
                    .entry(entry.id())
                    .or_default()
                    .insert(id.clone(), selection.explain());
                if let Some(active) = selection.winner {
                    entry.config.project_tools.insert(id.clone(), active.spec);
                }
            }
        }
        entry.config.offline = effective.settings.offline;
        let tools: BTreeMap<_, _> = effective
            .tool_configs
            .iter()
            .map(|(id, tool)| (id, (tool.version(), tool.to_request_options())))
            .collect();
        entry.config.project_context = serde_json::to_string(&(
            &effective.settings,
            &effective.tool_aliases,
            &effective.sources,
            effective.registries(),
            &tools,
        ))?;
    }
    for entry in &entries {
        if let Some(unit) = &entry.unit {
            if entries.iter().any(|other| {
                other.unit.as_ref() == Some(unit)
                    && other.config.project_context != entry.config.project_context
            }) {
                return Err(anyhow!(
                    "{}: shared workspace has conflicting effective tool settings or sources",
                    unit.root.display()
                ));
            }
        }
    }
    let selected = select_projects(&entries, &cwd, &options);
    if !options.filter.is_empty() && selected.is_empty() {
        return Err(anyhow!(
            "`--filter` matched no project: {}",
            options.filter.join(", ")
        ));
    }
    for operand in &options.providers {
        if !selected
            .iter()
            .any(|entry| operand == &entry.id() || operand == &*entry.project.provider)
        {
            return Err(anyhow!("no matching dependency project for `{operand}`"));
        }
    }
    if !options.list && !options.dry_run && !options.verify {
        for entry in &selected {
            for source in &entry.config.config_sources {
                app.ensure_config_trusted(source, &[osdk_core::trust::Scope::Deps])?;
            }
        }
    }
    let mut resolved = Vec::new();
    for entry in selected {
        let unit = entry.unit.clone();
        let mut project = entry.project.clone();
        let mut rooted = (entry.id(), entry.source.clone());
        if let Some(unit) = &unit {
            if project.root != unit.root {
                println!("{} selects shared installation in {}; coverage expands to the native workspace", entry.id(), unit.root.display());
            }
            let owner = entries
                .iter()
                .find(|candidate| {
                    candidate.project.root == unit.root
                        && candidate.project.provider == unit.provider
                })
                .ok_or_else(|| anyhow!("workspace installation root is not enabled"))?;
            project = owner.project.clone();
            rooted = (owner.id(), owner.source.clone());
            if resolved.iter().any(|prior: &Resolved| {
                prior.project.root == project.root && prior.project.provider == project.provider
            }) {
                continue;
            }
        }
        let config = entry.config.clone();
        // Every member's set-aside lockfiles, not only the selected one's: the
        // installation covers the whole workspace.
        let notes: Vec<String> = match &unit {
            Some(unit) => entries
                .iter()
                .filter(|other| other.unit.as_ref() == Some(unit))
                .flat_map(|other| &other.ignored_locks)
                .map(|lock| lock.note(&unit.provider))
                .collect(),
            None => Vec::new(),
        };
        let schema = deps::provider_schema(&project.provider);
        let mut choice = deps::select_installer(&project, &[])?;
        if let Some(version) = config.project_tools.get(&*project.provider) {
            choice.version = Some(version.clone());
        }
        let (mut plan, native_lock) = plan_project(
            app,
            &mut project,
            &choice,
            &config,
            unit.as_ref(),
            &options,
            None,
        )?;
        if options.frozen {
            require_frozen(&plan, &entry.id())?;
        }
        // A custom `run` goes through the same adapter as a built-in plan: it
        // decides from the program and this command's own arguments, so a
        // filtered `pnpm install` gets the selected registry while explicit
        // registry arguments, `deps.env` and process variables still pass
        // through, and a program that is no package manager is left untouched.
        let declared_env = plan.env.clone();
        let mut context = source_context(app, &config)?;
        // Dry-run/freshness must not probe; explicit mappings still apply.
        context.config.settings.offline = true;
        let evidence = osdk_core::package_sources::apply(
            &context,
            &plan.cwd,
            &plan.program,
            resolved_tool_versions(app, &config)
                .get("yarn")
                .map(String::as_str),
            &plan.args,
            &mut plan.env,
        )
        .await?;
        if options.explain {
            println!("    sources: {evidence}");
            let candidates: Vec<_> =
                osdk_core::package_sources::native_files(&plan.cwd, &plan.program, &|key| {
                    plan.env
                        .get(key)
                        .cloned()
                        .or_else(|| std::env::var(key).ok())
                })
                .into_iter()
                .filter(|path| path.is_file())
                .collect();
            println!("    fingerprint inputs: {candidates:?}; not an effective discovery chain; native winner and interpolation delegated to manager");
            let tracked =
                osdk_core::package_sources::invocation_files(&plan.cwd, &plan.program, &plan.args);
            println!("    tracked inputs: {:?}", tracked.files);
            if let Some(reason) = &tracked.incomplete {
                println!("    tracked inputs incomplete: {reason}");
            }
            if let Some(evidence) = tool_evidence.get(&rooted.0) {
                for (id, selection) in evidence {
                    let pinned_installer = id == &plan.tool && choice.version.is_some();
                    if !plan.frozen && !pinned_installer && osdk_core::execution::enabled(&context)
                    {
                        if let Ok(backend) = app.registry.get(id) {
                            let actual = osdk_core::execution::resolve_without_probes(
                                &context,
                                backend.as_ref(),
                                &plan.cwd,
                            )?;
                            println!(
                                "    {id}: {}; verification deferred until execution",
                                serde_json::to_string(&actual.evidence)?
                            );
                            continue;
                        }
                    }
                    println!("    {id}: {selection}; managed authority for frozen/pinned plans");
                }
            }
        }
        let decision = if osdk_core::execution::enabled(&source_context(app, &config)?) {
            state::Decision::Stale(
                "system tool policy: host execution is revalidated on every run".into(),
            )
        } else {
            decide(
                app,
                schema,
                &project,
                &config,
                &plan,
                unit.as_ref(),
                native_lock.as_ref(),
            )?
        };
        let lock_path = external_lock
            .clone()
            .unwrap_or_else(|| project.root.join(crate::lockfile::LOCKFILE_NAME));
        resolved.push(Resolved {
            schema,
            rooted: Some(rooted),
            project,
            choice,
            config,
            plan,
            declared_env,
            decision,
            unit,
            native_lock,
            lock_path,
            notes,
        });
    }
    if resolved.is_empty() {
        println!("no matching deps providers are configured");
        return Ok(());
    }
    order_by_depends(&mut resolved)?;

    if options.verify {
        validate_lock_ownership(&resolved)?;
        return verify(app, &resolved);
    }

    if options.list {
        for item in &resolved {
            println!(
                "{}  {}  {}",
                item.label(),
                if item.decision.is_fresh() {
                    "fresh"
                } else {
                    "stale"
                },
                item.project.root.display()
            );
            if options.explain {
                if let Some((_, pattern)) = &item.rooted {
                    println!("    from root: {pattern}");
                }
                if let Some(reason) = item.decision.reason() {
                    println!("    reason: {reason}");
                }
                println!("    config sources: {:?}", item.config.config_sources);
                println!(
                    "    installer: {} ({:?})",
                    item.choice.provider, item.choice.origin
                );
                println!(
                    "    effective: auto={}, timeout={:?}, sources={:?}, outputs={:?}",
                    item.config.auto,
                    item.config.timeout,
                    effective_sources(item.schema, &item.config),
                    effective_outputs(item.schema, &item.config)
                );
                for note in &item.notes {
                    println!("    note: {note}");
                }
                if let Some(unit) = &item.unit {
                    println!(
                        "    coverage: {} {:?}",
                        if item.config.run.is_none() {
                            "native workspace"
                        } else {
                            "unverified custom run; declared members"
                        },
                        unit.coverage()
                    );
                }
                println!("    command:   {}", display_command(item));
            }
        }
        return Ok(());
    }

    validate_lock_ownership(&resolved)?;
    // Members of one npm workspace share one `node_modules` that `npm ci`
    // replaces as a whole. A selection covering several members of the same
    // root is installed in one coordinated command; a member is never installed
    // on its own while another selected member shares the root, because that
    // would clear it.
    let mut npm_groups: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    for (index, item) in resolved.iter().enumerate() {
        if let Some(root) = npm_shared_root(item) {
            if root == item.project.root
                && !item.plan.args.iter().any(|arg| arg == "--workspaces=false")
            {
                if deps::workspace::declaring_npm_workspace_root(
                    &root,
                    item.config.project_config.as_deref().and_then(Path::parent),
                )?
                .is_some()
                {
                    anyhow::bail!("npm would leave the nested workspace at {}. Select its members explicitly or remove it from the outer workspace", root.display());
                }
                if npm_install_policy(&item.plan, &root).has_workspace_filter() {
                    anyhow::bail!(
                        "cannot guarantee the full npm install at {} with a workspace filter. Remove workspace/workspaces from the npm environment or .npmrc, or select individual members",
                        root.display()
                    );
                }
            }
            npm_groups.entry(root).or_default().push(index);
        }
    }
    // Even a filtered npm ci cleans every declared member's node_modules.
    // Reject collisions before any prerequisite runs or writes state.
    for (root, indices) in &npm_groups {
        let independent = independent_npm_members(root)?;
        for member in &independent {
            if npm_groups.contains_key(member) {
                anyhow::bail!(
                    "npm at {} can clear node_modules in the independent npm project {}. Install the shared workspace first, then the independent project separately",
                    root.display(), member.display()
                );
            }
        }
        if options.force || indices.iter().any(|&i| !resolved[i].decision.is_fresh()) {
            check_independent_npm_outputs(root, &independent)?;
        }
    }
    let multi_groups: BTreeMap<PathBuf, Vec<usize>> = npm_groups
        .into_iter()
        .filter(|(_, indices)| indices.len() >= 2)
        .collect();
    // Validate every coordinated group before any unit runs: one `npm ci`
    // cannot vary build-script permission, environment, offline mode or source
    // selection per member, and a conflict must not surface after unrelated
    // `depends` steps have already executed.
    for (root, indices) in &multi_groups {
        ensure_group_settings_match(&resolved, indices, root)?;
    }
    // Run in units: one coordinated command per shared npm root, one command
    // per other provider. `depends` is evaluated between units, so a group
    // waits for every member's external prerequisites and a dependent waits for
    // the whole group.
    for unit in plan_units(&resolved, &multi_groups)? {
        run_unit(app, &mut resolved, &unit, &options).await?;
    }
    Ok(())
}

/// One command the execution loop runs: a coordinated npm workspace install or
/// a single provider's own plan.
enum ExecutionUnit {
    Group(Vec<usize>),
    Single(usize),
}

impl ExecutionUnit {
    fn members(&self) -> Vec<usize> {
        match self {
            ExecutionUnit::Group(indices) => indices.clone(),
            ExecutionUnit::Single(index) => vec![*index],
        }
    }
}

/// Order the units so every `depends` edge runs before its dependent.
///
/// Individual providers were already ordered by `order_by_depends`; this pass
/// exists because a coordinated npm group is atomic. A member whose
/// prerequisite is another group's member cannot run until that whole group
/// has, and a dependent of a member must wait for the whole group too.
fn plan_units(
    resolved: &[Resolved],
    multi_groups: &BTreeMap<PathBuf, Vec<usize>>,
) -> anyhow::Result<Vec<ExecutionUnit>> {
    let mut units: Vec<ExecutionUnit> = Vec::new();
    let mut unit_of = vec![usize::MAX; resolved.len()];
    for index in 0..resolved.len() {
        if unit_of[index] != usize::MAX {
            continue;
        }
        if let Some(root) = npm_shared_root(&resolved[index]) {
            if let Some(indices) = multi_groups.get(&root) {
                for &member in indices {
                    unit_of[member] = units.len();
                }
                units.push(ExecutionUnit::Group(indices.clone()));
                continue;
            }
        }
        unit_of[index] = units.len();
        units.push(ExecutionUnit::Single(index));
    }

    let mut done = vec![false; units.len()];
    let mut ordered: Vec<usize> = Vec::with_capacity(units.len());
    while ordered.len() < units.len() {
        let mut progressed = false;
        for unit in 0..units.len() {
            if done[unit] || !unit_ready(resolved, unit, &units, &unit_of, &done) {
                continue;
            }
            done[unit] = true;
            ordered.push(unit);
            progressed = true;
        }
        if !progressed {
            let stuck: Vec<&str> = units
                .iter()
                .enumerate()
                .filter(|(unit, _)| !done[*unit])
                .flat_map(|(_, unit)| unit.members())
                .map(|index| &*resolved[index].project.provider)
                .collect();
            return Err(anyhow!(
                "`depends` forms a cycle among: {}; break it in osdk.toml",
                stuck.join(", ")
            ));
        }
    }
    let mut slots: Vec<Option<ExecutionUnit>> = units.into_iter().map(Some).collect();
    Ok(ordered
        .into_iter()
        .map(|unit| slots[unit].take().expect("each unit is ordered once"))
        .collect())
}

/// Whether every `depends` edge leaving `unit` has already run.
///
/// An edge inside the unit is satisfied by the unit's own command; that is what
/// lets several members of one npm root be installed together.
fn unit_ready(
    resolved: &[Resolved],
    unit: usize,
    units: &[ExecutionUnit],
    unit_of: &[usize],
    done: &[bool],
) -> bool {
    units[unit].members().into_iter().all(|index| {
        resolved[index].config.depends.iter().all(|need| {
            resolved
                .iter()
                .enumerate()
                .filter(|(_, candidate)| depends_matches(&resolved[index], candidate, need))
                .all(|(other, _)| unit_of[other] == unit || done[unit_of[other]])
        })
    })
}

/// One lifecycle for a provider's own plan and a coordinated npm install.
/// Command construction may differ, but locking, revalidation, invalidation and
/// successful publication must not drift between single and grouped selections.
async fn run_unit(
    app: &mut App,
    resolved: &mut [Resolved],
    unit: &ExecutionUnit,
    options: &DepsOptions,
) -> anyhow::Result<()> {
    let indices = unit.members();
    let first = indices[0];
    let system_policy =
        osdk_core::execution::enabled(&source_context(app, &resolved[first].config)?);
    let shared_npm =
        resolved[first].project.provider == "npm" && resolved[first].native_lock.is_some();
    for &index in &indices {
        if let Some(reason) = &resolved[index].plan.downgraded_reason {
            println!("warning: {reason}");
        }
    }
    // Non-shared providers keep their early skip. A real shared installation
    // can only reuse evidence after acquiring the ownership-root lock.
    if !options.force
        && !system_policy
        && (options.dry_run || !shared_npm)
        && indices
            .iter()
            .all(|&index| resolved[index].decision.is_fresh())
    {
        for &index in &indices {
            println!("{} is up to date", resolved[index].label());
        }
        return Ok(());
    }
    if options.explain {
        for &index in &indices {
            let item = &resolved[index];
            if let Some(reason) = item.decision.reason() {
                println!("{}: {reason}", item.project.provider);
            }
            for note in &item.notes {
                println!("note: {note}");
            }
        }
    }
    if options.dry_run {
        let plan = unit_plan(resolved, unit)?;
        println!(
            "would run in {}: {}",
            plan.cwd.display(),
            unit_display(&resolved[first], &plan)
        );
        return Ok(());
    }

    let item = &resolved[first];
    let lock_root = install_lock_root(&item.project, item.native_lock.as_ref()).to_path_buf();
    let independent = if shared_npm {
        independent_npm_members(&lock_root)?
    } else {
        Vec::new()
    };
    // Take parent and child locks in path order. A competing independent
    // install must finish before we recheck its receipt, or start after us.
    let mut installation_locks = Vec::new();
    for root in std::iter::once(&lock_root).chain(&independent) {
        let state_path = state::state_path(&app.ctx.dirs.cache, root);
        let lock_path = app
            .ctx
            .dirs
            .cache
            .join("deps-install-locks")
            .join(state_path.file_name().unwrap())
            .with_extension("lock");
        installation_locks.push(osdk_core::lock::FileLock::acquire(&lock_path)?);
    }
    if !options.force && !system_policy {
        let mut all_fresh = true;
        for &index in &indices {
            let item = &resolved[index];
            if !decide(
                app,
                item.schema,
                &item.project,
                &item.config,
                &item.plan,
                item.unit.as_ref(),
                item.native_lock.as_ref(),
            )?
            .is_fresh()
            {
                all_fresh = false;
                break;
            }
        }
        if all_fresh {
            for &index in &indices {
                println!(
                    "{} is up to date after waiting for shared installation",
                    resolved[index].label()
                );
            }
            return Ok(());
        }
    }

    check_independent_npm_outputs(&lock_root, &independent)?;
    let item = &mut resolved[first];
    let tools = ensure_tools(app, item, options.no_install_tools).await?;
    let command = ProviderCommand::resolve(app, item, &tools)?;
    if item.plan.frozen
        && item
            .native_lock
            .as_ref()
            .is_some_and(|owner| owner.status == NativeLockStatus::CargoUnavailable)
    {
        (item.plan, item.native_lock) = plan_project(
            app,
            &mut item.project,
            &item.choice,
            &item.config,
            item.unit.as_ref(),
            options,
            Some((&tools, &command)),
        )?;
        if options.frozen {
            require_frozen(&item.plan, &item.label())?;
        }
        if let Some(reason) = &item.plan.downgraded_reason {
            println!("warning: {reason}");
        }
        item.declared_env = item.plan.env.clone();
    }

    let mut plan = unit_plan(resolved, unit)?;
    let planned_env = std::mem::replace(&mut plan.env, resolved[first].declared_env.clone());
    let context = source_context(app, &resolved[first].config)?;
    let evidence = osdk_core::package_sources::apply(
        &context,
        &plan.cwd,
        &plan.program,
        tools
            .iter()
            .find(|tool| tool.id == "yarn")
            .map(|tool| tool.version.as_str()),
        &plan.args,
        &mut plan.env,
    )
    .await?;
    if options.explain {
        println!("    sources: {evidence}");
    }
    run_plan_parts(
        app,
        &plan,
        &resolved[first],
        &tools,
        &command,
        options.no_install_tools,
    )?;
    plan.env = planned_env;

    // Individual manifests keep their own records. Publish shared evidence only
    // when every member was recorded; system tools return no portable record.
    let mut scope = Vec::with_capacity(indices.len());
    for &index in &indices {
        if let Some(fingerprint) = record(app, &resolved[index], &tools)? {
            scope.push((resolved[index].project.root.clone(), fingerprint));
        }
    }
    if shared_npm && scope.len() == indices.len() {
        let execution = npm_execution_fingerprint(app, &plan, &resolved[first].config, &lock_root)?;
        record_npm_scope(app, &lock_root, &scope, &execution)?;
    }
    Ok(())
}

fn unit_display(item: &Resolved, plan: &RunPlan) -> String {
    if item.config.run.is_some() {
        display_command(item)
    } else {
        command_line(plan)
    }
}

/// The ownership root of an npm workspace member with a built-in plan.
///
/// Custom `run` lines promise no frozen install and are never coordinated.
fn npm_shared_root(item: &Resolved) -> Option<PathBuf> {
    if &*item.project.provider != "npm" || item.config.run.is_some() {
        return None;
    }
    item.native_lock.as_ref().map(|owner| owner.root.clone())
}

fn independent_npm_members(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut members = deps::workspace::npm_members(root)?;
    members.retain(|member| {
        deps::node::NPM
            .native_locks
            .iter()
            .any(|name| member.join(name).is_file())
    });
    Ok(members)
}

fn check_independent_npm_outputs(root: &Path, members: &[PathBuf]) -> anyhow::Result<()> {
    for member in members {
        let modules = member.join("node_modules");
        if modules.join(".package-lock.json").try_exists()? {
            anyhow::bail!(
                "npm at {} can clear the independent npm install in {}. Move that installation aside before reinstalling the shared workspace",
                root.display(), modules.display()
            );
        }
    }
    Ok(())
}

/// The root whose shared install lock serializes this provider's installs.
///
/// npm workspace members, the workspace root and a multi-member selection all
/// write into the ownership root's `node_modules`, so they must share one lock.
/// Other providers install into their own project root.
fn install_lock_root<'a>(
    project: &'a DetectedProject,
    native_lock: Option<&'a NativeLockOwner>,
) -> &'a Path {
    if &*project.provider == "npm" {
        native_lock
            .map(|owner| owner.root.as_path())
            .unwrap_or(&project.root)
    } else {
        &project.root
    }
}

/// Reject a coordinated install whose members disagree on settings that one
/// command cannot vary per member.
///
/// The group runs one `npm ci` in the ownership root. Build-script permission,
/// environment, offline mode, source/tool selection, the resolved tool versions
/// (for example a `.nvmrc` Node winner) and timeout come from that single
/// command, so taking them from the first selected member would silently apply
/// its policy to the others and record a lock command they never agreed to.
/// Members must configure them identically.
fn ensure_group_settings_match(
    resolved: &[Resolved],
    indices: &[usize],
    owner_root: &Path,
) -> anyhow::Result<()> {
    let first = &resolved[indices[0]];
    let first_env = grouped_environment(&first.declared_env);
    for &index in &indices[1..] {
        let member = &resolved[index];
        let mut differing: Vec<String> = Vec::new();
        if !same_execution(&first.plan, &member.plan) {
            differing.push("install command (allow_build_from_source/offline)".into());
        }
        let member_env = grouped_environment(&member.declared_env);
        if first_env != member_env {
            differing.push("environment".into());
            if let Some(note) = relative_config_note(&first_env, &member_env) {
                differing.push(note);
            }
        }
        if first.config.dir != member.config.dir {
            differing.push("dir".into());
        }
        if first.config.timeout != member.config.timeout {
            differing.push("timeout".into());
        }
        if first.config.project_tools != member.config.project_tools {
            differing.push("resolved tools".into());
        }
        if first.config.project_context != member.config.project_context {
            differing.push("sources/tool settings".into());
        }
        if !differing.is_empty() {
            return Err(anyhow!(
                "{} and {} share the npm workspace root {} but disagree on {}; \
                 one coordinated install cannot honor both, so give the members identical npm settings",
                first.label(),
                member.label(),
                owner_root.display(),
                differing.join(", ")
            ));
        }
    }
    Ok(())
}

/// Match keys as the child sees them, including npm's case-insensitive
/// config keys on Unix.
fn grouped_environment(env: &BTreeMap<String, String>) -> BTreeMap<String, &str> {
    env.iter()
        .map(|(key, value)| (canonical_npm_key(key), value.as_str()))
        .collect()
}

/// Show only the conflicting config locations, never the other settings.
fn relative_config_note(
    first: &BTreeMap<String, &str>,
    member: &BTreeMap<String, &str>,
) -> Option<String> {
    first.iter().find_map(|(key, value)| {
        let is_location = key.eq_ignore_ascii_case("npm_config_userconfig")
            || key.eq_ignore_ascii_case("npm_config_globalconfig")
            || key.eq_ignore_ascii_case("HOME")
            || key.eq_ignore_ascii_case("USERPROFILE");
        (is_location && member.get(key).is_some_and(|other| other != value)).then(|| {
            format!(
                "npm config location (`{key}` names {} for one member and {} for the other; \
                 a relative path is resolved from each member's own directory, so declare an absolute one)",
                value,
                member[key]
            )
        })
    })
}

/// The parts of a plan that a coordinated install executes once for all members.
///
/// The coordinated command supplies its own cwd and npm workspace selectors.
fn same_execution(left: &RunPlan, right: &RunPlan) -> bool {
    left.tool == right.tool
        && left.program == right.program
        && left.program_candidates == right.program_candidates
        && npm_policy_args(left).eq(npm_policy_args(right))
        && left.frozen == right.frozen
        && left.prelude == right.prelude
}

/// A member keeps its own input fingerprint. The shared execution fingerprint
/// and the policy comparison omit only the scope switches osdk supplies.
fn npm_policy_args(plan: &RunPlan) -> impl Iterator<Item = &str> {
    plan.args.iter().map(String::as_str).filter(|arg| {
        !arg.starts_with("--workspace=")
            && !matches!(
                *arg,
                "--workspaces=true" | "--workspaces=false" | "--include-workspace-root=false"
            )
    })
}

/// Only command construction differs for a coordinated npm selection.
fn unit_plan(resolved: &[Resolved], unit: &ExecutionUnit) -> anyhow::Result<RunPlan> {
    let indices = match unit {
        ExecutionUnit::Single(index) => return Ok(resolved[*index].plan.clone()),
        ExecutionUnit::Group(indices) => indices,
    };
    let owner_root = &resolved[indices[0]]
        .native_lock
        .as_ref()
        .expect("grouped npm items carry an ownership root")
        .root;
    if let Some(&index) = indices
        .iter()
        .find(|&&i| resolved[i].project.root == *owner_root)
    {
        return Ok(resolved[index].plan.clone());
    }
    let first = &resolved[indices[0]];
    let mut plan = first.plan.clone();
    let ceiling = first
        .config
        .project_config
        .as_deref()
        .and_then(Path::parent);
    // A nested root would redirect npm to its parent. Configured workspace
    // filters also make npm prefix unavailable at the root. In either case
    // start in a borrowing member and resolve the explicit filters there.
    let prefix = if deps::workspace::declaring_npm_workspace_root(owner_root, ceiling)?.is_some()
        || npm_install_policy(&plan, owner_root).has_workspace_filter()
    {
        "../".repeat(plan.cwd.strip_prefix(owner_root)?.components().count())
    } else {
        plan.cwd = owner_root.clone();
        String::new()
    };
    plan.args.retain(|arg| arg != "--workspace=.");
    for &index in indices {
        let member = &resolved[index].project.root;
        let relative = member.strip_prefix(owner_root).map_err(|_| {
            anyhow!(
                "npm workspace member {} is outside its ownership root {}",
                member.display(),
                owner_root.display()
            )
        })?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        plan.args.push(format!("--workspace={prefix}{relative}"));
    }
    Ok(plan)
}

fn plan_project(
    app: &App,
    project: &mut DetectedProject,
    choice: &InstallerChoice,
    config: &ProviderConfig,
    unit: Option<&deps::workspace::WorkspaceUnit>,
    options: &DepsOptions,
    prepared: Option<(&[ReadyTool], &ProviderCommand)>,
) -> anyhow::Result<(RunPlan, Option<NativeLockOwner>)> {
    let native_lock = if config.run.is_none() && matches!(&*project.provider, "cargo" | "npm") {
        let cwd = deps::effective_cwd(&project.root, config.dir.as_deref());
        // The configured `osdk.toml` bounds an npm workspace search: a lock
        // borrowed from above the tree that declared deps would be a guess.
        let ceiling = config.project_config.as_deref().and_then(Path::parent);
        let owner = deps::workspace::native_lock_owner(
            project,
            &cwd,
            ceiling,
            &CargoLockProbe {
                app,
                project_root: &project.root,
                choice,
                config,
                prepared,
                explain: options.explain,
            },
        )?;
        if options.explain {
            if !owner.inputs.is_empty() {
                let provider = if project.provider == "cargo" {
                    "Cargo"
                } else {
                    "npm"
                };
                println!("    {provider} workspace root: {}", owner.root.display());
                if let Some(lock) = &owner.lock {
                    println!("    native lock: {}", lock.display());
                }
            }
            if let Some(reason) = &owner.reason {
                println!("    native lock: {reason}");
            }
        }
        if project.provider == "cargo" {
            let keep_local_lock = cwd == project.root
                && match owner.status {
                    NativeLockStatus::CargoUnavailable => true,
                    // The shared proxy can still validate the local lock during
                    // fetch when it cannot provide usable workspace metadata.
                    NativeLockStatus::CargoWorkspaceUnknown => {
                        prepared.is_some_and(|(_, command)| command.cargo_proxy_toolchain.is_some())
                    }
                    // Keep the locked command for a confirmed workspace root,
                    // even if its effective lock path cannot be fingerprinted.
                    NativeLockStatus::CargoLockPathUnknown => {
                        dunce::canonicalize(&cwd).is_ok_and(|root| root == owner.root)
                    }
                    NativeLockStatus::Checked => false,
                };
            if !keep_local_lock {
                project.native_lock.clone_from(&owner.lock);
            }
        } else {
            // npm ownership only changes which lock is effective. The member's
            // manifest, cwd and installation scope stay the member's own.
            project.native_lock.clone_from(&owner.lock);
        }
        Some(owner)
    } else {
        None
    };
    let mut plan = deps::plan(
        project,
        choice,
        config,
        &resolved_tool_versions(app, config),
    )?;
    if project.provider == "npm" && config.run.is_none() {
        anchor_npm_config_paths(&plan.cwd, &mut plan.env, inherited_environment());
        if native_lock
            .as_ref()
            .is_some_and(|owner| owner.root != project.root)
        {
            // npm treats a cwd-inferred member as a default, so an inherited
            // workspace filter or .npmrc can silently select a different one.
            plan.args.extend(
                [
                    "--workspace=.",
                    "--workspaces=true",
                    "--include-workspace-root=false",
                ]
                .map(String::from),
            );
        } else if deps::workspace::npm_members(&project.root)?.is_empty() {
            // npm otherwise climbs even above the config ceiling and ignores
            // a local lock. --prefix=. would also relocate the global config.
            plan.args.push("--workspaces=false".into());
        } else if options.explain && !options.verify {
            println!("    npm prefix: workspace root checked before installation");
        }
    }
    if let Some(owner) = &native_lock {
        if project.provider == "cargo" {
            if options.frozen
                && !plan.frozen
                && owner.status == NativeLockStatus::CargoLockPathUnknown
            {
                plan.args.push("--locked".into());
                plan.frozen = true;
                plan.downgraded_reason = None;
            } else if let Some(reason) = owner.reason.as_ref().filter(|_| !plan.frozen) {
                plan.downgraded_reason =
                    Some(format!("{reason}; running `cargo fetch` without --locked"));
            }
        } else if let Some(reason) = owner.reason.as_ref().filter(|_| !plan.frozen) {
            // Keep npm's own note about what a non-frozen install would create,
            // and add the searched workspace root so the error names both the
            // member and the place a lock was expected.
            plan.downgraded_reason = Some(match plan.downgraded_reason.take() {
                Some(existing) => format!("{existing}; {reason}"),
                None => reason.clone(),
            });
        }
    }
    if unit.is_some_and(|unit| unit.provider == "uv") && config.run.is_none() {
        plan.args.push("--all-packages".into());
    }
    if config.offline {
        if config.run.is_some() {
            return Err(anyhow!(
                "offline mode cannot be guaranteed for a custom deps command"
            ));
        }
        match &*project.provider {
            "npm" | "pnpm" | "uv" | "pip-requirements" | "cargo" => {
                plan.args.push("--offline".into())
            }
            other => return Err(anyhow!("offline deps is not supported for `{other}`")),
        }
    }
    Ok((plan, native_lock))
}

fn require_frozen(plan: &RunPlan, label: &str) -> anyhow::Result<()> {
    if !plan.frozen {
        return Err(anyhow!(
            "`--frozen` requires a native lockfile and native frozen guarantees for `{label}`: {}",
            plan.downgraded_reason
                .as_deref()
                .unwrap_or("no native lockfile")
        ));
    }
    Ok(())
}

impl Resolved {
    /// How this provider is named in output: the rooted id when it came from a
    /// `roots` pattern, otherwise the plain provider name.
    ///
    /// Without it a monorepo with four `uv` packages prints `uv` four times with
    /// no way to tell the lines apart.
    fn label(&self) -> String {
        match &self.rooted {
            Some((id, _)) => id.clone(),
            None => self.project.provider.to_string(),
        }
    }
}

fn source_context(app: &App, config: &ProviderConfig) -> anyhow::Result<osdk_core::backend::Ctx> {
    let mut effective = match config.project_config.as_deref() {
        Some(path) => app.config_for_project(path)?,
        None => app.ctx.config.clone(),
    };
    if let Some(registries) = &config.registries {
        effective.sources.registries = registries.clone();
    }
    Ok(osdk_core::backend::Ctx {
        dirs: app.ctx.dirs.clone(),
        platform: app.ctx.platform,
        config: effective,
        client: app.ctx.client.clone(),
        cas: app.ctx.cas.clone(),
        show_progress: false,
    })
}

/// Sort providers so that everything a provider `depends` on runs before it.
///
/// A cycle is an error rather than a silently broken order: picking some order
/// anyway would make one of the steps run before its input existed, and the
/// failure would point at the wrong provider. Dependencies naming a provider that
/// is not configured are ignored -- that is a no-op, not a contradiction, since a
/// disabled provider has nothing to wait for.
fn order_by_depends(resolved: &mut Vec<Resolved>) -> anyhow::Result<()> {
    let mut ordered: Vec<usize> = Vec::with_capacity(resolved.len());
    let mut done: Vec<usize> = Vec::new();
    let mut remaining: Vec<usize> = (0..resolved.len()).collect();

    while !remaining.is_empty() {
        let ready = remaining.iter().position(|&index| {
            resolved[index].config.depends.iter().all(|need| {
                resolved
                    .iter()
                    .enumerate()
                    .filter(|&(_, candidate)| depends_matches(&resolved[index], candidate, need))
                    .all(|(other, _)| done.contains(&other))
            })
        });
        match ready {
            Some(position) => {
                let index = remaining.remove(position);
                done.push(index);
                ordered.push(index);
            }
            None => {
                let stuck: Vec<&str> = remaining
                    .iter()
                    .map(|&index| &*resolved[index].project.provider)
                    .collect();
                return Err(anyhow!(
                    "`depends` forms a cycle among: {}; break it in osdk.toml",
                    stuck.join(", ")
                ));
            }
        }
    }

    let mut by_index: Vec<Option<Resolved>> = resolved.drain(..).map(Some).collect();
    *resolved = ordered
        .into_iter()
        .map(|index| by_index[index].take().expect("each index appears once"))
        .collect();
    Ok(())
}

/// Whether `candidate` satisfies one `depends` entry of `item`.
///
/// A rooted id names exactly one provider; a bare provider name matches every
/// provider of that kind in the same project or shared workspace, matching how
/// `depends` is documented.
fn depends_matches(item: &Resolved, candidate: &Resolved, need: &str) -> bool {
    if need.starts_with("//") {
        need == candidate.label()
    } else {
        need == &*candidate.project.provider
            && (candidate.project.root == item.project.root
                || candidate
                    .unit
                    .as_ref()
                    .is_some_and(|unit| unit.members.contains(&item.project.root))
                || item
                    .unit
                    .as_ref()
                    .is_some_and(|unit| unit.members.contains(&candidate.project.root)))
    }
}

/// Reject shared provider records before running installers or verification.
fn validate_lock_ownership(resolved: &[Resolved]) -> anyhow::Result<()> {
    let mut owners = BTreeMap::new();
    for item in resolved {
        let key = (&item.lock_path, &item.project.provider);
        if let Some(previous) = owners.insert(key, &item.project.manifest) {
            if previous != &item.project.manifest {
                anyhow::bail!("shared dependency lock cannot represent distinct manifests for provider {}; use separate external bindings for independent projects", item.project.provider);
            }
        }
        crate::lockfile::validate_deps_manifest(
            &item.lock_path,
            &item.project.provider,
            &item.project.manifest,
        )?;
    }
    Ok(())
}

/// Check installed environments against the package managers' own receipts.
///
/// Two layers, cheapest first:
///
/// * **L1** -- is the native lockfile still the one osdk installed from? This
///   catches a drift freshness structurally cannot: the lock is untouched, so the
///   sources hash matches, but the environment was rebuilt by something else.
/// * **L2** -- does every entry in the receipt still exist, at the recorded size
///   and version?
///
/// The exit code is non-zero when anything is wrong, so this is usable as a CI
/// gate. `checked` is reported alongside, because "0 problems" and "nothing was
/// examined" must not read the same -- a verification that inspected nothing is
/// not a pass.
fn verify(app: &App, resolved: &[Resolved]) -> anyhow::Result<()> {
    use osdk_core::deps::verify as deep;

    let mut problems = 0usize;
    for item in resolved {
        println!("{}  {}", item.project.provider, item.project.root.display());

        // L1 first: it is one file read, and it explains an L2 failure when both
        // fire.
        let mut current_native_lock: Option<PathBuf> = None;
        let lock_path = &item.lock_path;
        if lock_path.is_file() {
            let locked = crate::lockfile::load(lock_path)?;
            if let Some(entry) = locked.deps.get(&*item.project.provider) {
                if let Some(native) = &entry.native_lock {
                    // A member's lock is normally recorded relative to its own
                    // `osdk.lock`, so it follows the project when it moves. Old
                    // records wrote the ancestor root lock as an absolute path;
                    // re-anchor those to the lock this checkout resolves now so
                    // L1 checks the same tree L2 does, instead of a directory
                    // that may no longer exist or may hold stale content.
                    let (path, display) = effective_native_lock_path(item, native, lock_path);
                    current_native_lock = Some(path.clone());
                    match deep::verify_native_lock_at(&path, &display, &native.sha256)? {
                        Some(finding) => {
                            problems += 1;
                            println!("    L1 {}", finding.describe());
                        }
                        None => println!("    L1 {display} matches osdk.lock"),
                    }
                }
            }
        }

        let report = match item.project.ecosystem {
            osdk_core::deps::Ecosystem::Node => {
                deep::verify_node(output_root(&item.project, item.native_lock.as_ref()))?
            }
            osdk_core::deps::Ecosystem::Python => deep::verify_python(&item.project.root, None)?,
            other => {
                println!("    L2 not implemented for {} yet", other.as_str());
                continue;
            }
        };
        if report.is_clean() {
            println!("    L2 {} entries verified", report.checked);
        } else {
            problems += report.findings.len();
            println!(
                "    L2 {} entries checked, {} problem(s):",
                report.checked,
                report.findings.len()
            );
            for finding in &report.findings {
                println!("       {}", finding.describe());
            }
        }

        // A member's packages live in the shared root `node_modules`, which a
        // different member's install can replace wholesale. When a round with
        // per-member evidence exists, a member it no longer names is not
        // installed even though the root receipt is present and clean.
        //
        // With no usable evidence -- a moved checkout, a pruned cache, or a
        // record from before the evidence model -- the receipt alone cannot
        // prove a member's packages are there, because it only lists what the
        // last install put down. Resolve the member's own declared dependencies
        // against the shared tree instead.
        if &*item.project.provider == "npm" {
            if let Some(owner) = &item.native_lock {
                // The current effective lock, re-anchored by L1 above when an
                // old absolute record pointed at a vanished checkout. Fall back
                // to the owner's own lock when there was no L1 record to read.
                let native_lock = current_native_lock.clone().or_else(|| owner.lock.clone());
                let path = state::state_path(&app.ctx.dirs.cache, &owner.root);
                let persisted = state::DepsState::load(&path)?;
                let evidence = persisted
                    .npm_scope
                    .as_ref()
                    .is_some_and(|scope| !scope.fingerprints.is_empty());
                let names_root = persisted.npm_scope_names(&owner.root, &owner.root);
                let names_member = persisted.npm_scope_names(&owner.root, &item.project.root);
                if evidence && !names_root && !names_member {
                    problems += 1;
                    println!(
                        "    L2 npm workspace installation at {} currently covers a different member",
                        owner.root.display()
                    );
                } else {
                    let report = deep::verify_npm_member_dependencies(
                        &item.project.root,
                        &owner.root,
                        native_lock.as_deref(),
                        npm_omits_dev(&item.plan, &owner.root),
                    )?;
                    if report.is_clean() {
                        if report.checked > 0 {
                            println!("    L2 {} member dependencies verified", report.checked);
                        }
                    } else {
                        problems += report.findings.len();
                        println!(
                            "    L2 {} member dependencies checked, {} problem(s):",
                            report.checked,
                            report.findings.len()
                        );
                        for finding in &report.findings {
                            println!("       {}", finding.describe());
                        }
                    }
                }
            }
        }
    }
    let _ = app;

    if problems > 0 {
        return Err(anyhow!(
            "{problems} problem(s) found; the installed environment does not match \
             what was installed. Note that re-running the installer may not fix it: \
             `uv pip sync` was measured not to repair a modified file, and a tampered \
             file can already be in the tool's global cache. Clear the cache and \
             reinstall."
        ));
    }
    Ok(())
}

/// The lock file to read for L1, and the spelling to report.
///
/// npm's current lock can differ from a still-valid relative record when a
/// member gains its own lock or a shrinkwrap supersedes a package-lock.
/// Anchor both verification layers to the same file we would record today.
fn effective_native_lock_path(
    item: &Resolved,
    native: &crate::lockfile::LockedDepsNativeLock,
    lock_path: &Path,
) -> (PathBuf, String) {
    use osdk_core::deps::verify as deep;

    let base = lock_path.parent().unwrap_or(&item.project.root);
    if let Some(owner) = item
        .native_lock
        .as_ref()
        .filter(|_| item.project.provider == "npm")
    {
        if let Some(lock) = &owner.lock {
            return (lock.clone(), crate::lockfile::relative_to_lock(base, lock));
        }
        // A former member cannot use its old ancestor lock once the workspace
        // no longer declares it. Keep non-native external bundle paths below.
        let name = native.path.rsplit(['/', '\\']).next().unwrap_or_default();
        if deps::node::NPM.native_locks.contains(&name)
            || deep::is_absolute_recorded_path(&native.path)
        {
            let missing = owner.root.join(if native.kind == "npm-shrinkwrap" {
                "npm-shrinkwrap.json"
            } else {
                "package-lock.json"
            });
            let display = crate::lockfile::relative_to_lock(base, &missing);
            return (missing, display);
        }
    }
    let resolved = deep::resolve_native_lock_path(base, &native.path);
    (resolved, native.path.clone())
}

/// A tool `deps` resolved, and the bin directories it contributes.
struct ReadyTool {
    id: String,
    version: String,
    role: ToolRole,
    bin_dirs: Vec<PathBuf>,
    system: Option<osdk_core::execution::SystemTarget>,
    /// The backend's own process environment -- the managed package caches,
    /// such as pnpm's store. Empty for a system tool, which keeps the user's.
    env: BTreeMap<String, String>,
}

/// Resolve every tool a provider needs, installing the missing ones through
/// osdk's existing install path.
///
/// Installing is delegated, not reimplemented. `install_one_without_shims`
/// already carries source selection, verification, attestation and the CAS; a
/// second installer here would have to duplicate all of it to be equally honest,
/// and the copy would be the one that rots. The tools land where every other
/// osdk install lands -- an isolated install root -- never in the project:
/// `deps` puts *dependencies* in the project, while the package manager that
/// installs them is a tool.
async fn ensure_tools(
    app: &mut App,
    item: &Resolved,
    no_install_tools: bool,
) -> anyhow::Result<Vec<ReadyTool>> {
    let Some(path) = item.config.project_config.as_deref() else {
        return ensure_tools_in_context(app, item, no_install_tools).await;
    };
    let config = app.config_for_project(path)?;
    let mut project_app = app.with_config(config)?;
    let result = Box::pin(ensure_tools_in_context(
        &mut project_app,
        item,
        no_install_tools,
    ))
    .await;
    app.invalidate_dynamic_scan();
    result
}

async fn ensure_tools_in_context(
    app: &mut App,
    item: &Resolved,
    no_install_tools: bool,
) -> anyhow::Result<Vec<ReadyTool>> {
    let mut ready = Vec::new();
    // A custom provider declares no tools of its own: its `run` line invokes
    // whatever is already available, which in practice is what `depends` brought
    // in. Inventing a tool requirement for it would be guessing at the command.
    let Some(schema) = item.schema else {
        return Ok(ready);
    };
    for required in schema.required_tools {
        let (spec, request, backend, installed) = match select_tool(
            app,
            required,
            &item.choice,
            &item.config,
            &item.project.root,
            item.plan.frozen,
        )? {
            ToolSelection::System(tool) => {
                ready.push(tool);
                continue;
            }
            ToolSelection::Managed {
                spec,
                request,
                backend,
                installed,
            } => (spec, request, backend, installed),
        };
        let version = match installed {
            Some(version) => {
                backend.ensure_post_install(&app.ctx, &version)?;
                version
            }
            None => {
                if no_install_tools {
                    return Err(anyhow!(
                        "deps provider `{}` needs `{}`, which is not installed, and \
                         `--no-install-tools` forbids installing it; \
                         run `osdk install {spec}` first",
                        schema.id,
                        required.id
                    ));
                }
                for source in &item.config.config_sources {
                    app.ensure_config_trusted(source, &[osdk_core::trust::Scope::Install])?;
                }
                println!("installing {spec} for deps provider `{}`", schema.id);
                let (_, installed) =
                    crate::commands::install_one_without_shims(app, &request, false).await?;
                installed
            }
        };

        ready.push(ready_managed_tool(
            app,
            backend.as_ref(),
            required,
            &version,
        )?);
    }
    let mut env = item.plan.env.clone();
    env.insert(
        "PATH".into(),
        osdk_core::execution::path_with(
            &app.ctx,
            ready
                .iter()
                .filter(|t| t.role == ToolRole::Runtime)
                .chain(ready.iter().filter(|t| t.role != ToolRole::Runtime))
                .flat_map(|t| t.bin_dirs.clone()),
        )?,
    );
    for tool in &mut ready {
        if let Some(target) = &mut tool.system {
            target.verify(&app.ctx, &env)?;
            tool.version = target.version.clone().expect("verified");
        }
    }
    Ok(ready)
}

enum ToolSelection {
    System(ReadyTool),
    Managed {
        spec: String,
        request: ToolRequest,
        backend: std::sync::Arc<dyn osdk_core::backend::Backend>,
        installed: Option<ToolVersion>,
    },
}

/// Resolve the declared tool without installing it or running post-install work.
fn select_tool(
    app: &App,
    required: &deps::RequiredTool,
    choice: &InstallerChoice,
    config: &ProviderConfig,
    project_root: &Path,
    frozen: bool,
) -> anyhow::Result<ToolSelection> {
    // An installer's version can be pinned by the manifest's
    // `packageManager` field. A runtime's cannot, so it comes from `[tools]`
    // or, failing that, whatever is already installed.
    let pinned = match required.role {
        ToolRole::Installer => choice.version.clone(),
        ToolRole::Runtime => None,
    };
    let spec = match &pinned {
        Some(version) => format!("{}@{version}", required.id),
        None => match config
            .project_tools
            .get(required.id)
            .or_else(|| app.ctx.config.global_tools.get(required.id))
        {
            Some(configured) => format!("{}@{configured}", required.id),
            None => required.id.to_string(),
        },
    };
    let mut request =
        ToolRequest::parse(&spec).with_context(|| format!("parsing deps tool request `{spec}`"))?;
    crate::commands::inherit_configured_options_from(
        &mut request,
        &app.ctx.config.tool_configs,
        &app.ctx.config.tools,
        None,
    );
    let backend = app.registry.get(&request.backend)?;
    // Frozen native plans and pinned installer choices retain managed
    // replay authority. A host executable is never a portable lock entry.
    if !frozen && pinned.is_none() && osdk_core::execution::enabled(&app.ctx) {
        if let Some(osdk_core::execution::ExecutionTarget::System(target)) =
            osdk_core::execution::resolve_declared(&app.ctx, backend.as_ref(), project_root)?.target
        {
            return Ok(ToolSelection::System(ReadyTool {
                id: required.id.into(),
                version: String::new(),
                role: required.role,
                bin_dirs: vec![target.bin_dir().to_path_buf()],
                system: Some(target),
                env: BTreeMap::new(),
            }));
        }
    }
    if required.role == ToolRole::Runtime {
        if let Some(active) = osdk_core::version::resolver::resolve_active_config_declared(
            required.id,
            project_root,
            &app.ctx.config,
            backend.idiomatic_files(),
        )? {
            request.spec = if active.is_range {
                osdk_core::version::VersionSpec::parse_range(&active.spec)?
            } else {
                osdk_core::version::VersionSpec::parse(&active.spec)
            };
        }
    }
    let request = crate::commands::expand_request_alias(app, backend.as_ref(), &request)?;

    // Already installed means nothing is acquired, which is the distinction
    // `--no-install-tools` draws: it forbids *acquiring* a tool, not using
    // one the user installed themselves.
    let resolved = if request.backend.contains(':') {
        crate::commands::installed_dynamic_match(app, backend.as_ref(), &request)
    } else {
        let installed = backend.list_installed(&app.ctx)?;
        crate::commands::select_installed_version(&request.backend, &request.spec, installed)
            .ok()
            .map(|version| {
                let mut version = ToolVersion::new(&request.backend, &version);
                version.options.extend(request.options.clone());
                version
            })
    };
    Ok(ToolSelection::Managed {
        spec,
        request,
        backend,
        installed: resolved,
    })
}

fn ready_managed_tool(
    app: &App,
    backend: &dyn osdk_core::backend::Backend,
    required: &deps::RequiredTool,
    version: &ToolVersion,
) -> anyhow::Result<ReadyTool> {
    let bin_dirs = backend
        .bin_paths(&app.ctx, version)
        .with_context(|| format!("resolving bin directories for {}", version.backend))?;
    let env = backend
        .exec_env(&app.ctx, version)
        .with_context(|| format!("resolving environment for {}", version.backend))?;
    Ok(ReadyTool {
        id: required.id.to_string(),
        version: version.version.clone(),
        role: required.role,
        bin_dirs,
        system: None,
        env,
    })
}

/// Use the same managed Rust toolchain as a locked fetch. The metadata query
/// can also run during preview, before execution is authorized.
struct CargoLockProbe<'a> {
    app: &'a App,
    project_root: &'a Path,
    choice: &'a InstallerChoice,
    config: &'a ProviderConfig,
    prepared: Option<(&'a [ReadyTool], &'a ProviderCommand)>,
    explain: bool,
}

impl deps::workspace::NativeLockProbe for CargoLockProbe<'_> {
    fn query(
        &self,
        program_candidates: &[String],
        args: &[&str],
        cwd: &Path,
    ) -> std::io::Result<Option<NativeLockQuery>> {
        (|| -> anyhow::Result<_> {
            let project_app;
            let app = if let Some(path) = self.config.project_config.as_deref() {
                project_app = self.app.with_config(self.app.config_for_project(path)?)?;
                &project_app
            } else {
                self.app
            };
            let installed;
            let tools = if let Some((tools, _)) = self.prepared {
                tools
            } else {
                let required = &deps::provider_schema("cargo").unwrap().required_tools[0];
                let ToolSelection::Managed {
                    backend,
                    installed: Some(version),
                    ..
                } = select_tool(
                    app,
                    required,
                    self.choice,
                    self.config,
                    self.project_root,
                    true,
                )?
                else {
                    return Ok(None);
                };
                installed = [ready_managed_tool(
                    app,
                    backend.as_ref(),
                    required,
                    &version,
                )?];
                &installed
            };
            let program;
            let path;
            let (program, path) = if let Some((_, prepared)) = self.prepared {
                (&prepared.program, &prepared.path)
            } else {
                // Preview uses the normal managed lookup, but only runs Cargo
                // from the toolchain itself. A shared bin may contain a proxy.
                let Some(candidate) = find_tool_program("rust", program_candidates, tools)
                    .filter(|program| cargo_in_toolchain(program, tools))
                else {
                    return Ok(None);
                };
                program = candidate;
                path = tool_path(app, tools)?;
                (&program, &path)
            };
            if self.explain && args[0] == "metadata" {
                println!("    Cargo workspace query: {}", program.display());
            }
            let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            // Take configuration paths from the same tool/provider overlay
            // as fetch. Keep other provider overrides, including executable
            // hooks, out of the read-only query.
            let probe_env = child_env(&self.config.env, tools)
                .into_iter()
                .filter(|(key, _)| {
                    [
                        "CARGO_HOME",
                        "RUSTUP_HOME",
                        "RUSTUP_TOOLCHAIN",
                        CARGO_LOCKFILE_ENV,
                        home_key,
                    ]
                    .iter()
                    .any(|name| matches_os_env_key(key.as_ref(), name))
                });
            let mut command = std::process::Command::new(program);
            command
                .args(args)
                .current_dir(cwd)
                .env("PATH", path)
                .envs(probe_env);
            if let Some((_, prepared)) = self.prepared {
                prepared.configure_cargo_proxy(&mut command, true);
            }
            let env_path = |name| {
                command
                    .get_envs()
                    .find(|(key, _)| matches_os_env_key(key, name))
                    .and_then(|(_, value)| value.map(PathBuf::from))
                    .or_else(|| std::env::var_os(name).map(PathBuf::from))
            };
            let cargo_home = env_path("CARGO_HOME")
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| cwd.join(path))
                .or_else(|| {
                    let home = match env_path(home_key) {
                        Some(home) if !home.as_os_str().is_empty() => Some(home),
                        // An empty child override masks the parent's profile,
                        // so our own home_dir() could report the wrong home.
                        Some(_) if std::env::var_os(home_key).is_some_and(|v| !v.is_empty()) => {
                            None
                        }
                        _ => std::env::home_dir(),
                    };
                    home.map(|home| cwd.join(home).join(".cargo"))
                });
            let cargo_lockfile_override = cargo_lockfile_env(&command);
            Ok(Some(NativeLockQuery {
                output: command.output()?,
                cargo_home,
                cargo_lockfile_override,
            }))
        })()
        .map_err(std::io::Error::other)
    }
}

fn cargo_in_toolchain(program: &Path, tools: &[ReadyTool]) -> bool {
    program.parent() == tools[0].bin_dirs.first().map(PathBuf::as_path)
}

fn matches_os_env_key(key: &OsStr, name: &str) -> bool {
    if cfg!(windows) {
        key.eq_ignore_ascii_case(OsStr::new(name))
    } else {
        key == name
    }
}

fn cargo_lockfile_env(command: &std::process::Command) -> Option<PathBuf> {
    let configured = command
        .get_envs()
        .find(|(key, _)| matches_os_env_key(key, CARGO_LOCKFILE_ENV));
    let inherited =
        std::env::vars_os().find(|(key, _)| matches_os_env_key(key, CARGO_LOCKFILE_ENV));
    // Command merges Windows keys case-insensitively and retains the
    // inherited spelling when replacing a value. Cargo's config lookup then
    // requires the exact uppercase key in that merged environment.
    let key = inherited
        .as_ref()
        .map(|(key, _)| key.as_os_str())
        .or_else(|| configured.map(|(key, _)| key))?;
    if key != CARGO_LOCKFILE_ENV {
        return None;
    }
    let value = match configured {
        Some((_, value)) => value,
        None => inherited.as_ref().map(|(_, value)| value.as_os_str()),
    };
    value.and_then(OsStr::to_str).map(PathBuf::from)
}

/// The launch settings shared by a prepared provider's probe and install.
struct ProviderCommand {
    program: PathBuf,
    path: OsString,
    cargo_proxy_toolchain: Option<String>,
}

impl ProviderCommand {
    fn resolve(app: &App, item: &Resolved, tools: &[ReadyTool]) -> anyhow::Result<Self> {
        let plan = &item.plan;
        let program = resolve_program(plan, tools).ok_or_else(|| {
            anyhow!(
                "could not find `{}` in the install for `{}`",
                plan.program_candidates.join("` or `"),
                plan.tool
            )
        })?;
        let path = tool_path(app, tools)?;
        // Windows CreateProcess only tries .exe for bare names. Resolve
        // custom commands such as pnpm.cmd against the same child PATH.
        let program = crate::commands::resolve_program_in_dirs(
            &program,
            &std::env::split_paths(&path).collect::<Vec<_>>(),
        );
        let cargo_proxy_toolchain = (item.project.provider == "cargo"
            && item.config.run.is_none()
            && tools[0].system.is_none()
            && !cargo_in_toolchain(&program, tools))
        .then(|| tools[0].version.clone());
        Ok(Self {
            program,
            path,
            cargo_proxy_toolchain,
        })
    }

    fn configure_cargo_proxy(&self, command: &mut std::process::Command, no_install_tools: bool) {
        if let Some(toolchain) = &self.cargo_proxy_toolchain {
            // The shared executable selects its toolchain through rustup,
            // independently of the toolchain bin directories on PATH.
            command.env("RUSTUP_TOOLCHAIN", toolchain);
            if no_install_tools {
                command.env("RUSTUP_AUTO_INSTALL", "0");
            }
        }
    }
}

/// Run one plan, used both for a provider's own plan and for the coordinated
/// command a shared npm workspace installs with.
fn run_plan_parts(
    app: &App,
    plan: &RunPlan,
    item: &Resolved,
    tools: &[ReadyTool],
    prepared: &ProviderCommand,
    no_install_tools: bool,
) -> anyhow::Result<()> {
    for tool in tools {
        if let Some(target) = &tool.system {
            target.command(&app.ctx, &target.tool)?;
        }
    }
    // Already absolute: the provider resolved \[deps.<p>].dir\ against the project
    // root. Joining again would be a no-op for an absolute path but would quietly
    // change meaning if a provider ever returned a relative one.
    let cwd = &plan.cwd;
    let mut external_env: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
    for tool in tools {
        if let Some(target) = &tool.system {
            target.restore_environment(&mut external_env);
        }
    }
    // npm lowercases `npm_config_*` and the last entry in `environ` wins, so
    // leaving an inherited `NPM_CONFIG_X` beside a declared `npm_config_x`
    // makes the winner depend on the order Rust happens to emit. Drop the
    // inherited spelling so the child has exactly one value per setting.
    let shadowed = shadowed_npm_config_keys(&external_env, &plan.env);
    for key in &shadowed {
        external_env.remove(key);
    }
    let system = tools.iter().any(|t| t.system.is_some());
    let child_env = child_env(&plan.env, tools);
    let command = |args: &[String]| {
        let mut command = std::process::Command::new(&prepared.program);
        apply_inherited_environment(&mut command, &external_env, &shadowed, system);
        command
            .args(args)
            .current_dir(cwd)
            .env("PATH", &prepared.path)
            .envs(&child_env);
        prepared.configure_cargo_proxy(&mut command, no_install_tools);
        command
    };
    let timeout = item.config.timeout;
    if let Some(owner) = npm_shared_root(item) {
        if *cwd == owner && !plan.args.iter().any(|arg| arg == "--workspaces=false") {
            check_npm_prefix(command(&[]), &owner, timeout)?;
        }
        // An install failure leaves this invalid for both a member and a group.
        clear_npm_scope(app, &owner)?;
    }
    println!("{}", unit_display(item, plan));

    // Prelude steps run first, with the same program, cwd and environment. A
    // failure here stops the run: continuing would hand the main command an
    // environment the tool already said it could not build.
    for step in &plan.prelude {
        run_bounded(command(step), timeout)?;
    }
    run_bounded(command(&plan.args), timeout)?;
    Ok(())
}

/// npm may find an outer workspace above the configured search ceiling.
/// Ask the selected executable only on an authorized install, before npm can
/// clean the wrong tree. Never print its output or use it to access a path.
fn check_npm_prefix(
    mut command: std::process::Command,
    owner: &Path,
    timeout: Option<std::time::Duration>,
) -> anyhow::Result<()> {
    let limit = std::time::Duration::from_secs(15);
    command.args([
        "prefix",
        "--offline",
        "--ignore-scripts",
        "--no-update-notifier",
        "--logs-max=0",
        "--no-color",
        "--no-json",
        "--silent",
    ]);
    let output = osdk_core::tasks::tree::run_captured(
        &mut command,
        Some(timeout.unwrap_or(limit).min(limit)),
        None,
        128 * 1024,
    )?
    .ok_or_else(|| anyhow!("npm prefix timed out before installation"))?;
    if output.code != 0 || output.stdout_truncated || !npm_prefix_matches(&output.stdout, owner) {
        anyhow::bail!(
            "npm prefix did not confirm the workspace root at {}. Check the selected npm, select a member explicitly, or remove the nested root from the outer workspace",
            owner.display()
        );
    }
    Ok(())
}

fn npm_prefix_matches(stdout: &[u8], owner: &Path) -> bool {
    let Ok(text) = std::str::from_utf8(stdout) else {
        return false;
    };
    let mut lines = text.lines();
    let Some(line) = lines.next() else {
        return false;
    };
    let prefix = Path::new(line);
    lines.next().is_none()
        && prefix.is_absolute()
        && dunce::simplified(prefix) == dunce::simplified(owner)
}

/// Give a child the inherited environment, minus the spellings the plan
/// overrides under npm's case-insensitive `npm_config_*` names.
fn apply_inherited_environment(
    command: &mut std::process::Command,
    external_env: &std::collections::BTreeMap<OsString, OsString>,
    shadowed: &[OsString],
    system: bool,
) {
    if system {
        // System tools replace the whole environment; `external_env` already
        // had the shadowed spellings removed by the caller.
        command.env_clear().envs(external_env);
    } else {
        for key in shadowed {
            command.env_remove(key);
        }
    }
}

/// Inherited `npm_config_*` keys whose setting the plan also declares under a
/// different spelling.
fn shadowed_npm_config_keys(
    inherited: &std::collections::BTreeMap<OsString, OsString>,
    plan_env: &BTreeMap<String, String>,
) -> Vec<OsString> {
    let declared: std::collections::BTreeSet<String> = plan_env
        .keys()
        .filter(|key| key.to_ascii_lowercase().starts_with("npm_config_"))
        .map(|key| key.to_ascii_lowercase())
        .collect();
    inherited
        .keys()
        .filter(|key| {
            let Some(key) = key.to_str() else {
                return false;
            };
            let lower = key.to_ascii_lowercase();
            lower.starts_with("npm_config_")
                && declared.contains(&lower)
                && !plan_env.contains_key(key)
        })
        .cloned()
        .collect()
}

fn tool_path(app: &App, tools: &[ReadyTool]) -> anyhow::Result<OsString> {
    let separator = if cfg!(windows) { ";" } else { ":" };
    let mut path = OsString::new();
    for dir in tools
        .iter()
        .filter(|t| t.role == ToolRole::Runtime)
        .chain(tools.iter().filter(|t| t.role != ToolRole::Runtime))
        .flat_map(|tool| &tool.bin_dirs)
    {
        if !path.is_empty() {
            path.push(separator);
        }
        path.push(dir);
    }
    if let Some(inherited) = std::env::var_os("PATH") {
        if !inherited.is_empty() {
            path.push(separator);
            path.push(inherited);
        }
    }

    if tools.iter().any(|t| t.system.is_some()) {
        return Ok(osdk_core::execution::path_with(
            &app.ctx,
            tools
                .iter()
                .filter(|t| t.role == ToolRole::Runtime)
                .chain(tools.iter().filter(|t| t.role != ToolRole::Runtime))
                .flat_map(|t| t.bin_dirs.clone()),
        )?
        .into());
    }
    Ok(path)
}

/// The environment a deps command adds on top of what it inherits.
///
/// Each managed tool contributes what `osdk exec` would give it -- above all
/// the shared package caches. Without them the install depended on whether the
/// calling shell happened to be activated: from an IDE task, CI or
/// `pwsh -NoProfile`, pnpm picked its default store and refused a
/// `node_modules` that osdk had linked from the managed one
/// (`ERR_PNPM_UNEXPECTED_STORE`). The project's `[deps].env` is applied last so
/// an explicit setting still wins, and `PATH` stays the one `run_plan` built.
fn child_env(plan_env: &BTreeMap<String, String>, tools: &[ReadyTool]) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = tools
        .iter()
        .flat_map(|tool| &tool.env)
        .filter(|(key, _)| !key.eq_ignore_ascii_case("PATH"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    env.extend(
        plan_env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    env
}

/// Locate the installer program among the resolved bin directories.
///
/// Candidates are tried in order on Windows. Unix must skip Windows launchers:
/// distributions such as Yarn Classic ship both `yarn.cmd` and `yarn`. The
/// installer's own directories are searched first, then all of them, because npm
/// ships inside node's bin directory rather than its own.
fn resolve_program(plan: &RunPlan, tools: &[ReadyTool]) -> Option<PathBuf> {
    // A custom provider brings no tools of its own, so there are no install
    // directories to search: its `run` line names whatever `depends` made
    // available, or something already on PATH. Returning the name unresolved lets
    // the OS do the lookup against the PATH the child is given -- which is the
    // resolved tools first, then the inherited one.
    if tools.is_empty() {
        return plan.program_candidates.first().map(PathBuf::from);
    }
    find_tool_program(&plan.tool, &plan.program_candidates, tools).or_else(|| {
        plan.program_candidates
            .first()
            .filter(|candidate| {
                **candidate == plan.program
                    && (cfg!(windows)
                        || ![".exe", ".cmd", ".bat"]
                            .iter()
                            .any(|suffix| candidate.ends_with(suffix)))
            })
            .map(PathBuf::from)
    })
}

fn find_tool_program(
    installer: &str,
    candidates: &[String],
    tools: &[ReadyTool],
) -> Option<PathBuf> {
    let installer_first = tools
        .iter()
        .filter(|tool| tool.role == ToolRole::Installer || tool.id == installer);
    for tool in installer_first.chain(tools.iter()) {
        if let Some(target) = &tool.system {
            if tool.id == installer {
                return Some(target.executable.clone());
            }
            continue;
        }
        if let Some(program) = find_program(candidates, tool.bin_dirs.iter()) {
            return Some(program);
        }
    }
    None
}

fn find_program<'a>(
    candidates: &[String],
    dirs: impl Iterator<Item = &'a PathBuf> + Clone,
) -> Option<PathBuf> {
    for candidate in candidates {
        if !cfg!(windows)
            && [".exe", ".cmd", ".bat"]
                .iter()
                .any(|suffix| candidate.ends_with(suffix))
        {
            continue;
        }
        for dir in dirs.clone() {
            let path = dir.join(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Persist what happened: freshness state, then the lock entry.
///
/// Both only after a successful run. Recording freshness for a failed install
/// would make the next run report "up to date" for a tree that was never
/// populated, turning one visible failure into a silently broken working tree.
fn record(app: &App, item: &Resolved, tools: &[ReadyTool]) -> anyhow::Result<Option<String>> {
    // External tools are host state, not managed receipts or portable lock
    // entries. Conservatively rerun system-enabled deps instead of recording
    // unverifiable freshness for a mutable host toolchain.
    if tools.iter().any(|tool| tool.system.is_some()) {
        return Ok(None);
    }
    let command = freshness_command(
        app,
        &item.plan,
        &item.config,
        &resolved_tool_versions(app, &item.config),
    )?
    .0;
    let sources = tracked_sources(
        item.schema,
        &item.config,
        item.unit.as_ref(),
        item.native_lock.as_ref(),
    );
    let existing: Vec<PathBuf> = sources
        .iter()
        .map(|source| item.project.root.join(source))
        .filter(|path| path.is_file())
        .collect();
    let outputs: Vec<(PathBuf, bool)> = effective_outputs(item.schema, &item.config)
        .into_iter()
        .map(|(path, required)| {
            (
                output_root(&item.project, item.native_lock.as_ref()).join(path),
                required,
            )
        })
        .collect();

    let state_path = state::state_path(&app.ctx.dirs.cache, &item.project.root);
    let mut persisted = state::DepsState::load(&state_path)?;
    let fingerprint = persisted.record(
        &item.project.provider,
        &state::Inputs {
            sources: &existing,
            declared_sources: !sources.is_empty(),
            command: &command,
            outputs: &outputs,
        },
    )?;
    if item.config.run.is_none() {
        if let Some(unit) = &item.unit {
            persisted
                .providers
                .get_mut(&*item.project.provider)
                .unwrap()
                .coverage = unit.coverage();
        }
    }
    persisted.save(&state_path)?;

    let installer_version = tools
        .iter()
        .find(|tool| tool.role == ToolRole::Installer)
        .map(|tool| tool.version.clone());
    let runtime = tools
        .iter()
        .find(|tool| tool.role == ToolRole::Runtime)
        .map(|tool| format!("{}@{}", tool.id, tool.version));

    // Cargo may have planned a locked fetch from a local lock without
    // confirming which lock the command consumed.
    let native_lock = match &item.native_lock {
        Some(owner) => owner.lock.as_deref(),
        None => item.project.native_lock.as_deref(),
    };
    let lock_path = &item.lock_path;
    crate::lockfile::merge_deps(
        lock_path,
        &item.project.provider,
        crate::lockfile::DepsRecord {
            installer: item.choice.provider.to_string(),
            installer_version,
            runtime,
            project_root: &item.project.root,
            manifest: &item.project.manifest,
            native_lock,
            run: display_command(item),
            index: None,
            allow_build_from_source: item.config.allow_build_from_source,
        },
    )?;
    Ok(Some(fingerprint))
}

/// Record one successful install round at the npm ownership root.
///
/// Keyed by the ownership root rather than the member, so installing one member
/// invalidates every other member's freshness: they share one `node_modules`
/// that `npm ci` replaced as a whole. Each entry binds the member to the input
/// fingerprint it had when the round installed it, so a root round -- which
/// records only `.` -- cannot revive a member's older fingerprint.
fn record_npm_scope(
    app: &App,
    owner_root: &Path,
    members: &[(PathBuf, String)],
    execution: &str,
) -> anyhow::Result<()> {
    let path = state::state_path(&app.ctx.dirs.cache, owner_root);
    let mut persisted = state::DepsState::load(&path)?;
    persisted.record_npm_scope(owner_root, members, execution);
    persisted.save(&path)?;
    Ok(())
}

/// Invalidate the npm scope before a shared install starts.
///
/// A failed or interrupted command leaves this empty record behind on purpose:
/// freshness treats it as no evidence, so the next run reinstalls instead of
/// trusting a tree the failed command may have half-replaced.
fn clear_npm_scope(app: &App, owner_root: &Path) -> anyhow::Result<()> {
    let path = state::state_path(&app.ctx.dirs.cache, owner_root);
    let mut persisted = state::DepsState::load(&path)?;
    persisted.clear_npm_scope();
    persisted.save(&path)?;
    Ok(())
}

/// Materialize declared dependencies ahead of another command, when stale.
///
/// Called by a **bare** `install`, `run` and `exec`. Three properties are
/// deliberate, each with a test that fails without it:
///
/// * **Only freshness is checked, never `--verify`.** The hash comparison is a
///   cache hit in the common case and costs well under a millisecond (measured:
///   0.16ms for a 20KiB lock, 2.06ms for a 2MiB monorepo lock). The deep receipt
///   scan is seconds, and seconds in front of every `osdk run` would make users
///   disable the whole mechanism. `--verify` stays explicit.
/// * **A fresh provider costs nothing beyond that check.** No installer is
///   spawned, so a warm project pays the millisecond and nothing else.
/// * **Never for a command with explicit operands.** `osdk install node` asks for
///   one tool; also rewriting the project's dependency tree would be a side
///   effect nobody asked for. Same rule as explicit operands skipping lock replay.
///
/// Errors propagate: if dependencies were meant to be ready and could not be made
/// ready, running the real command against a known-wrong environment is worse.
pub async fn materialize_auto(app: &mut App) -> anyhow::Result<()> {
    // Cheapest possible exit, before touching the filesystem: a project with no
    // `[deps]` section pays nothing for this feature existing.
    if app.ctx.config.deps.providers.is_empty() && app.ctx.config.deps.projects.is_empty() {
        return Ok(());
    }

    // Boxed on this edge, and the reason is worth keeping. `deps` transitively
    // awaits the entire install pipeline, so giving it a *second* async caller
    // makes the compiler inline a second copy of that future -- and the sum
    // overflowed the main thread's 1MB stack. The symptom was not subtle but was
    // deeply misleading: `osdk --version` died too, because a frame is reserved on
    // entry regardless of which branch runs. Boxing `materialize_auto` itself does
    // nothing here; the large part is what this function *contains*, not what
    // contains it.
    Box::pin(deps(app, auto_options())).await
}

/// The flag set an automatic run uses.
///
/// Split out from [`materialize_auto`] so the promises it makes are a value a test
/// can inspect. Two of them are load-bearing and neither is observable from the
/// outside once an install has run.
fn auto_options() -> DepsOptions {
    DepsOptions {
        providers: Vec::new(),
        list: false,
        dry_run: false,
        force: false,
        explain: false,
        skip: Vec::new(),
        // Acquiring a package manager is part of making dependencies ready, so
        // this path allows it. `--no-deps` opts out of the whole step rather than
        // half of it.
        no_install_tools: false,
        frozen: false,
        // An automatic run covers every declared root; narrowing it by path is an
        // explicit request, never a default.
        filter: Vec::new(),
        // Load-bearing: freshness only, never the deep receipt scan. Freshness is
        // sub-millisecond; the scan is seconds, and seconds in front of every
        // `osdk run` would get the whole mechanism switched off.
        verify: false,
        // An auto run covers only providers that asked for it.
        auto_only: true,
        // Not listing, so this is irrelevant; set explicitly rather than relying
        // on a default that could change.
        list_all: false,
    }
}

fn select_projects<'a>(
    entries: &'a [deps::catalog::ProjectEntry],
    cwd: &Path,
    options: &DepsOptions,
) -> Vec<&'a deps::catalog::ProjectEntry> {
    let wide = options.list_all
        || !options.filter.is_empty()
        || (options.providers.is_empty() && !options.list);
    entries
        .iter()
        .filter(|entry| {
            let provider = &*entry.project.provider;
            let id = entry.id();
            let nearest = !entries.iter().any(|other| {
                other.project.provider == entry.project.provider
                    && cwd.starts_with(&other.project.root)
                    && other.project.root.starts_with(&entry.project.root)
                    && other.project.root != entry.project.root
            });
            let intervening_manifest = deps::provider_schema(provider).is_some_and(|schema| {
                cwd.ancestors()
                    .take_while(|directory| *directory != entry.project.root)
                    .any(|directory| directory.join(schema.primary_manifest()).is_file())
            });
            let local = cwd.starts_with(&entry.project.root) && nearest && !intervening_manifest;
            let selected = if options.providers.is_empty() {
                wide || local
            } else {
                options
                    .providers
                    .iter()
                    .any(|operand| operand == &id || (operand == provider && (wide || local)))
            };
            selected
                && (!options.auto_only || entry.config.auto)
                && !options
                    .skip
                    .iter()
                    .any(|skip| skip == provider || skip == &id)
                && (options.filter.is_empty()
                    || options
                        .filter
                        .iter()
                        .any(|pattern| deps::path_matches(pattern, &entry.relative)))
        })
        .collect()
}

/// Tool versions osdk already resolved, so a provider that dispatches on the
/// major (yarn) sees the same version that will actually run.
fn resolved_tool_versions(app: &App, config: &ProviderConfig) -> BTreeMap<String, String> {
    let mut versions = app.ctx.config.global_tools.clone();
    versions.extend(config.project_tools.clone());
    let ids: std::collections::BTreeSet<_> = deps::PROVIDERS
        .iter()
        .flat_map(|schema| schema.required_tools.iter().map(|tool| tool.id))
        .collect();
    for id in ids {
        if let Ok(backend) = app.registry.get(id) {
            if let Ok(installed) = backend.list_installed(&app.ctx) {
                let mut installed: Vec<_> = installed;
                installed.sort();
                versions.insert(format!("{id}:installed"), installed.join(","));
            }
        }
    }
    versions
}

fn decide(
    app: &App,
    schema: Option<&'static DepsProviderSchema>,
    project: &DetectedProject,
    config: &ProviderConfig,
    plan: &RunPlan,
    unit: Option<&deps::workspace::WorkspaceUnit>,
    native_lock: Option<&NativeLockOwner>,
) -> anyhow::Result<state::Decision> {
    if plan.frozen && native_lock.is_some_and(|owner| !owner.inputs_complete) {
        return Ok(state::Decision::Stale(
            "Cargo cannot establish freshness from the tracked workspace inputs".into(),
        ));
    }
    let sources = tracked_sources(schema, config, unit, native_lock);
    let existing: Vec<PathBuf> = sources
        .iter()
        .map(|source| project.root.join(source))
        .filter(|path| path.is_file())
        .collect();
    let outputs: Vec<(PathBuf, bool)> = effective_outputs(schema, config)
        .into_iter()
        .map(|(path, required)| (output_root(project, native_lock).join(path), required))
        .collect();
    let path = state::state_path(&app.ctx.dirs.cache, &project.root);
    let persisted = state::DepsState::load(&path)?;
    let (command, incomplete) =
        freshness_command(app, plan, config, &resolved_tool_versions(app, config))?;
    // An incomplete reference closure means the fingerprint does not describe
    // everything the installer will read, so freshness cannot be established.
    // Treat it as stale: at worst the installer runs again, never a skipped
    // install over changed inputs.
    if let Some(reason) = incomplete {
        return Ok(state::Decision::Stale(format!(
            "requirements reference closure is incomplete: {reason}"
        )));
    }
    let fingerprint = state::input_hash(&existing, &command)?;
    // npm replaces the whole shared `node_modules` on every install, so a
    // member's own hash is not enough: the last install at the ownership root
    // must have actually installed this member, with this input fingerprint and
    // this execution configuration.
    if &*project.provider == "npm" {
        if let Some(owner) = native_lock {
            let owner_path = state::state_path(&app.ctx.dirs.cache, &owner.root);
            let owner_state = state::DepsState::load(&owner_path)?;
            let execution = npm_execution_fingerprint(app, plan, config, &owner.root)?;
            if !owner_state.npm_scope_covers(
                &owner.root,
                &project.root,
                Some(&fingerprint),
                Some(&execution),
            ) {
                return Ok(state::Decision::Stale(npm_scope_reason(
                    &owner_state,
                    &owner.root,
                    &project.root,
                )));
            }
        }
    }
    let inputs = state::Inputs {
        sources: &existing,
        declared_sources: !sources.is_empty(),
        command: &command,
        outputs: &outputs,
    };
    Ok(state::decide_with_fingerprint(
        &inputs,
        persisted.providers.get(&*project.provider),
        &fingerprint,
    )?)
}

/// Why the recorded npm round does not cover `project_root`.
///
/// Naming another member and having no usable evidence at all are different
/// problems: the first says the tree belongs to a sibling, the second says the
/// cache predates the evidence model or was cleared. Only the first should read
/// as "covers a different member".
fn npm_scope_reason(state: &state::DepsState, owner_root: &Path, project_root: &Path) -> String {
    let evidence = state
        .npm_scope
        .as_ref()
        .is_some_and(|scope| !scope.fingerprints.is_empty());
    let names_root = state.npm_scope_names(owner_root, owner_root);
    let names_member = state.npm_scope_names(owner_root, project_root);
    if evidence && !names_root && !names_member {
        format!(
            "the npm workspace installation at {} covers a different member",
            owner_root.display()
        )
    } else {
        format!(
            "the npm workspace installation at {} does not cover this project's last successful install",
            owner_root.display()
        )
    }
}

/// Fingerprint the settings a shared npm install actually executed with.
///
/// A coordinated group runs the first member's plan at the ownership root with
/// `--workspace` arguments; selecting that member alone runs the same policy in
/// the member directory. Both must produce the same fingerprint so a member the
/// group installed is reused instead of reinstalled, while any change to the
/// tools, environment (including `npm_config_omit`), offline mode or
/// build-script permission makes the evidence stale. The working directory and
/// the `--workspace` selection are therefore excluded.
fn npm_execution_fingerprint(
    app: &App,
    plan: &RunPlan,
    config: &ProviderConfig,
    owner_root: &Path,
) -> anyhow::Result<String> {
    let versions = resolved_tool_versions(app, config);
    let args: Vec<&str> = npm_policy_args(plan).collect();
    let env: Vec<String> = plan
        .env
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let policy = npm_install_policy(plan, owner_root).fingerprint();
    let versions: Vec<String> = versions
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let prelude: Vec<String> = plan.prelude.iter().map(|step| step.join(" ")).collect();
    // Earlier rounds could have installed an ancestor or a different member.
    // A matching root command alone cannot establish their actual scope.
    let command = format!(
        "npm_scope=explicit\ntool={}\nprogram={}\ncandidates={}\nargs={}\nenv={}\npolicy={}\nprelude={}\nfrozen={}\noffline={}\nscripts={}\nversions={}",
        plan.tool,
        plan.program,
        plan.program_candidates.join(" "),
        args.join(" "),
        env.join(" "),
        policy,
        prelude.join(" | "),
        plan.frozen,
        config.offline,
        config.allow_build_from_source,
        versions.join(" "),
    );
    Ok(state::input_hash(&[], &command)?)
}

/// The environment npm will actually see for settings that decide the install.
///
/// `run_plan_parts` hands the child the process environment with the plan's
/// declared `[deps].env` applied on top (an empty declared value included, so it
/// clears an inherited one). Reconstruct that same order here so execution, the
/// root fingerprint and `--verify` judge one set of inputs.
///
/// Besides the policy keys (`NODE_ENV`, `npm_config_*`) this keeps the home
/// directory variables: npm resolves its user `.npmrc` from the effective
/// environment too, so a plan that overrides `HOME`, `USERPROFILE` or
/// `npm_config_userconfig` must move the config file it reads. A full
/// environment clone would hash unrelated variables.
fn effective_npm_environment(
    inherited: impl Iterator<Item = (String, String)>,
    plan_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    // npm reads `npm_config_*` case-insensitively and lowercases the key, so
    // `NPM_CONFIG_USERCONFIG` and `npm_config_userconfig` are one setting. The
    // two must be collapsed onto a single name with the plan's value winning;
    // keeping both let a `BTreeMap` walk pick the inherited uppercase spelling
    // over a declared lowercase one purely by sort order.
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in inherited.filter(|(key, _)| npm_effective_key(key)) {
        env.insert(canonical_npm_key(&key), value);
    }
    for (key, value) in plan_env.iter().filter(|(key, _)| npm_effective_key(key)) {
        env.insert(canonical_npm_key(key), value.clone());
    }
    env
}

/// npm lowercases its config keys on every platform. Windows also treats
/// other environment names case-insensitively, so a declared `UserProfile`
/// must override an inherited `USERPROFILE` before anchoring its path.
fn canonical_npm_key(key: &str) -> String {
    if key.to_ascii_lowercase().starts_with("npm_config_") {
        key.to_ascii_lowercase()
    } else if cfg!(windows) {
        key.to_ascii_uppercase()
    } else {
        key.to_string()
    }
}

/// The process environment as owned strings, the base layer under `[deps].env`.
fn inherited_environment() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
}

fn npm_policy_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("NODE_ENV") || key.to_ascii_lowercase().starts_with("npm_config_")
}

/// Keys that decide npm's install policy, plus the ones that locate its user
/// config. `npm_config_userconfig` is already covered by `npm_policy_key`; the
/// home variables are only needed to build the default `$HOME/.npmrc` path.
fn npm_effective_key(key: &str) -> bool {
    npm_policy_key(key)
        || key.eq_ignore_ascii_case("HOME")
        || key.eq_ignore_ascii_case("USERPROFILE")
}

/// The member child reads a relative config from its own working directory.
/// Preserve that location when a coordinated install moves to the root. Use
/// the same overlay as the fingerprint, including an explicit empty value.
fn anchor_npm_config_paths(
    cwd: &Path,
    env: &mut BTreeMap<String, String>,
    inherited: impl Iterator<Item = (String, String)>,
) {
    let effective = effective_npm_environment(inherited, env);
    for key in [
        "npm_config_userconfig",
        "npm_config_globalconfig",
        "HOME",
        "USERPROFILE",
    ] {
        let Some(value) = effective.get(key) else {
            continue;
        };
        if value.is_empty() || Path::new(value).is_absolute() {
            continue;
        }
        let joined = cwd.join(value);
        let anchored = dunce::canonicalize(&joined)
            .unwrap_or_else(|_| osdk_core::fs::normalize_lexically(&joined));
        // Leave one unambiguous value even when the plan contains different
        // spellings of the same npm option on a case-sensitive host.
        env.retain(|declared, _| canonical_npm_key(declared) != key);
        env.insert(key.to_string(), anchored.to_string_lossy().into_owned());
    }
}

/// The `.npmrc` files npm reads for this ownership root, lowest precedence
/// first: explicit global config, user config, then the project config.
///
/// `env` must already be the effective child environment: a declared
/// `npm_config_userconfig`, `HOME` or `USERPROFILE` in `[deps].env` overrides
/// the inherited value, exactly as it does for the child. An empty value falls
/// through, matching npm's loader, which skips empty variables.
///
/// npm resolves a relative user config path against its own working directory,
/// so `cwd` must be the directory the npm child runs in. For a member selected
/// from outside its directory that is the member, not the osdk process cwd.
fn npm_config_files(owner_root: &Path, cwd: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    // The effective map already collapsed `npm_config_*` aliases onto their
    // lowercase name, so these are exact lookups: no key can shadow another by
    // the order a map happens to iterate.
    let lookup = |key: &str| {
        env.get(key)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    };
    let mut files = Vec::new();
    if let Some(global) = lookup("npm_config_globalconfig") {
        files.push(cwd.join(global));
    }
    let user = lookup("npm_config_userconfig")
        .map(|value| cwd.join(value))
        .or_else(|| {
            lookup("HOME")
                .or_else(|| lookup("USERPROFILE"))
                .map(|home| cwd.join(home).join(".npmrc"))
        });
    if let Some(user) = user {
        files.push(user);
    }
    files.push(owner_root.join(".npmrc"));
    files
}

/// The single npm install policy used by execution, the root fingerprint and
/// `--verify`.
fn npm_install_policy(
    plan: &RunPlan,
    owner_root: &Path,
) -> osdk_core::deps::npm_policy::NpmInstallPolicy {
    npm_install_policy_with(inherited_environment(), plan, owner_root)
}

/// `npm_install_policy` with the inherited layer supplied, so a test can drive
/// the exact priority execution uses without mutating the process environment.
fn npm_install_policy_with(
    inherited: impl Iterator<Item = (String, String)>,
    plan: &RunPlan,
    owner_root: &Path,
) -> osdk_core::deps::npm_policy::NpmInstallPolicy {
    let env = effective_npm_environment(inherited, &plan.env);
    osdk_core::deps::npm_policy::NpmInstallPolicy::resolve(
        &env,
        &npm_config_files(owner_root, &plan.cwd, &env),
    )
}

/// Whether this plan's effective npm configuration skips `devDependencies`.
///
/// `npm ci` derives this from `NODE_ENV`, `omit`, `include`, `production` and
/// `only` (environment over `.npmrc`); verify has to apply the same rule before
/// it reports a member's dev-only dependency as missing.
fn npm_omits_dev(plan: &RunPlan, owner_root: &Path) -> bool {
    npm_install_policy(plan, owner_root).omits_dev()
}

/// The directory a provider's outputs live in.
///
/// A workspace member's install is hoisted to the lock owner: npm places
/// `node_modules` beside the root `package-lock.json`, not beside the member.
/// Looking for it under the member would report every legal install as missing.
/// With no owner (or for providers whose owner is the project itself) this is
/// just the project root.
fn output_root<'a>(
    project: &'a DetectedProject,
    native_lock: Option<&'a NativeLockOwner>,
) -> &'a Path {
    native_lock
        .map(|owner| owner.root.as_path())
        .unwrap_or(&project.root)
}

fn tracked_sources(
    schema: Option<&'static DepsProviderSchema>,
    config: &ProviderConfig,
    unit: Option<&deps::workspace::WorkspaceUnit>,
    native_lock: Option<&NativeLockOwner>,
) -> Vec<String> {
    let mut sources = effective_sources(schema, config);
    if let Some(owner) = native_lock.filter(|_| !sources.is_empty()) {
        if !owner.inputs.is_empty() && !config.sources_explicit && config.sources.is_empty() {
            // The owner already tracks the effective lock as an absolute path.
            // Drop the provider's default lock entry so a member does not keep
            // an absent `package-lock.json` (or `Cargo.lock`) as a declared
            // input beside the one that is actually consumed.
            if let Some(schema) = schema {
                sources.retain(|source| !schema.native_locks.contains(&source.as_str()));
            }
        }
        sources.extend(
            owner
                .inputs
                .iter()
                .map(|path| path.to_string_lossy().into_owned()),
        );
    }
    if let Some(unit) = unit {
        sources.extend(
            unit.sources()
                .iter()
                .map(|path| path.to_string_lossy().into_owned()),
        );
    }
    sources.sort();
    sources.dedup();
    sources
}

/// Freshness sources for a provider, whether or not it has a built-in schema.
///
/// A custom provider has no defaults to fall back to: what the project declared
/// is all there is. Declaring nothing therefore means freshness cannot be
/// established, so it runs every time -- deliberately, rather than being treated
/// as "always fresh", which would be the vacuous-truth trap.
fn effective_sources(
    schema: Option<&'static DepsProviderSchema>,
    config: &ProviderConfig,
) -> Vec<String> {
    match schema {
        Some(schema) => deps::effective_sources(schema, config),
        None => config.sources.clone(),
    }
}

/// Outputs for a provider, as (path, required) pairs.
///
/// A custom provider's declared outputs are `Required`: the user named them as the
/// result of the step, so their absence means the step has not produced what it
/// promised. Built-in providers keep their own mix of required and
/// optional-once-seen.
fn effective_outputs(
    schema: Option<&'static DepsProviderSchema>,
    config: &ProviderConfig,
) -> Vec<(String, bool)> {
    match schema {
        Some(schema) => deps::effective_outputs(
            schema,
            config,
            config.outputs_explicit || !config.outputs.is_empty(),
        )
        .into_iter()
        .map(|spec| (spec.path, spec.required))
        .collect(),
        None => config
            .outputs
            .iter()
            .map(|path| (path.clone(), true))
            .collect(),
    }
}

fn freshness_command(
    app: &App,
    plan: &RunPlan,
    config: &ProviderConfig,
    versions: &BTreeMap<String, String>,
) -> anyhow::Result<(String, Option<String>)> {
    let mut paths = osdk_core::package_registry::managed_npm_config_files(&app.ctx);
    let inputs = osdk_core::package_sources::invocation_files(&plan.cwd, &plan.program, &plan.args);
    paths.extend(inputs.files);
    paths.extend(app.ctx.config.global_config_path.iter().cloned());
    let command = osdk_core::package_sources::fingerprint(
        &plan.cwd,
        &plan.program,
        &format!(
            "{plan:?}|{config:?}|{versions:?}|{:?}",
            app.ctx.config.settings.precedence
        ),
        &paths,
    )?;
    Ok((command, inputs.incomplete))
}

fn run_bounded(
    mut command: std::process::Command,
    timeout: Option<std::time::Duration>,
) -> anyhow::Result<()> {
    use osdk_core::tasks::tree;
    let (mut child, mut handle) = tree::spawn_in_tree(&mut command)?;
    match tree::wait_with_timeout(&mut child, &mut handle, timeout)? {
        Some(0) => Ok(()),
        Some(code) => Err(anyhow!("deps command failed with exit code {code}")),
        None => Err(anyhow!("deps command timed out; process tree terminated")),
    }
}

/// Safe diagnostic command. Freshness hashes execution material separately.
fn display_command(item: &Resolved) -> String {
    if item.config.run.is_some() {
        return format!(
            "custom command {} [arguments and environment redacted]",
            item.project.provider
        );
    }
    command_line(&item.plan)
}

fn command_line(plan: &RunPlan) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (key, value) in &plan.env {
        let safe = matches!(
            (key.as_str(), value.as_str()),
            ("UV_PYTHON_DOWNLOADS", "never")
                | ("GOTOOLCHAIN", "local")
                | ("YARN_ENABLE_SCRIPTS", "false" | "true")
                | ("UV_INDEX_STRATEGY", "first-index")
        );
        parts.push(format!(
            "{key}={}",
            if safe { value.as_str() } else { "[redacted]" }
        ));
    }
    let program = plan.program.clone();
    // Show prelude structure without exposing credential-bearing values.
    for step in &plan.prelude {
        parts.push(format!(
            "{program} {}",
            step.iter()
                .map(|arg| osdk_core::package_sources::display_value(arg))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        parts.push("&&".to_string());
    }
    parts.push(program);
    parts.extend(plan.args.iter().map(|arg| {
        let arg = osdk_core::package_sources::display_value(arg);
        if arg.chars().any(char::is_whitespace) {
            serde_json::to_string(&arg).unwrap()
        } else {
            arg.clone()
        }
    }));
    parts.join(" ")
}

/// With no `[deps]` section, say what was found and how to opt in -- do not act.
fn report_undeclared(cwd: &Path, disabled: &[String]) -> anyhow::Result<()> {
    let all: Vec<&'static DepsProviderSchema> = deps::PROVIDERS.to_vec();
    let detected = deps::discover(cwd, None, &all)?;
    if detected.is_empty() {
        println!("no `[deps]` section, and no known dependency manifests nearby");
        return Ok(());
    }
    // Group by manifest, not by provider. Four Node providers all read
    // `package.json`, so listing one line each would claim four findings where
    // there is one project and make the reader think a choice had been made for
    // them. The choice is theirs, so the candidates are shown as candidates.
    let mut by_manifest: Vec<(&Path, Vec<&DetectedProject>)> = Vec::new();
    for project in &detected {
        match by_manifest
            .iter_mut()
            .find(|(path, _)| *path == project.manifest)
        {
            Some((_, providers)) => {
                if !providers
                    .iter()
                    .any(|other| other.provider == project.provider)
                {
                    providers.push(project);
                }
            }
            None => by_manifest.push((&project.manifest, vec![project])),
        }
    }

    if disabled.is_empty() {
        println!("no `[deps]` section; found manifests osdk could manage:");
    } else {
        println!("no deps providers enabled; found manifests osdk could manage:");
    }
    for (manifest, projects) in by_manifest {
        let providers: Vec<_> = projects.iter().map(|project| &*project.provider).collect();
        println!("  {}", manifest.display());
        println!("    candidates: {}", providers.join(", "));
        // Ownership spans all manifests of the ecosystem at this root. A
        // requirements.txt next to pyproject.toml is not an independent root.
        let peers: Vec<_> = detected
            .iter()
            .filter(|p| p.root == projects[0].root && p.ecosystem == projects[0].ecosystem)
            .collect();
        let suggestion = match peers.as_slice() {
            [first, ..] if first.ecosystem == deps::Ecosystem::Node => {
                deps::node::suggested_provider(&peers)
            }
            [only] => Some(&*only.provider),
            _ => {
                let mut locked = peers.iter().filter(|p| p.native_lock.is_some());
                match (locked.next(), locked.next()) {
                    (Some(owner), None) => Some(&*owner.provider),
                    _ => None,
                }
            }
        };
        if let Some(provider) = suggestion {
            if !providers.contains(&provider) {
                continue;
            }
            if disabled.iter().any(|id| id == provider) {
                println!(
                    "    {}",
                    osdk_core::t!("msg.deps_owner_disabled", provider = provider)
                );
                continue;
            }
            println!(
                "    {}",
                osdk_core::t!("msg.deps_suggest_provider", provider = provider)
            );
        } else {
            println!("    {}", osdk_core::t!("msg.deps_check_owner"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        auto_options, child_env, command_line, resolve_program, tracked_sources, ReadyTool,
        ToolRole,
    };
    use osdk_core::deps::workspace::{NativeLockOwner, NativeLockStatus};
    use osdk_core::deps::{
        node, DetectedProject, Ecosystem, InstallerChoice, InstallerOrigin, ProviderConfig,
    };
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// A minimal npm `RunPlan` whose declared `[deps].env` is `env`, for the
    /// policy tests that need a real plan without touching the process
    /// environment.
    fn npm_plan(root: &std::path::Path, env: BTreeMap<String, String>) -> osdk_core::deps::RunPlan {
        let project = DetectedProject {
            provider: "npm".into(),
            ecosystem: Ecosystem::Node,
            root: root.to_path_buf(),
            manifest: root.join("package.json"),
            native_lock: Some(root.join("package-lock.json")),
            declared_manager: None,
        };
        let config = ProviderConfig {
            env,
            ..Default::default()
        };
        let choice = InstallerChoice {
            provider: "npm".into(),
            origin: InstallerOrigin::Default,
            version: None,
        };
        node::plan(&project, &choice, &config, &BTreeMap::new()).unwrap()
    }

    #[test]
    fn unit_plan_keeps_single_scope_and_only_combines_selected_npm_members() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let items: Vec<_> = [".", "packages/one", "packages/two"]
            .into_iter()
            .map(|member| {
                let project = DetectedProject {
                    provider: "npm".into(),
                    ecosystem: Ecosystem::Node,
                    root: root.join(member),
                    manifest: root.join(member).join("package.json"),
                    native_lock: Some(root.join("package-lock.json")),
                    declared_manager: None,
                };
                let config = ProviderConfig::default();
                let choice = InstallerChoice {
                    provider: "npm".into(),
                    origin: InstallerOrigin::Default,
                    version: None,
                };
                let plan = node::plan(&project, &choice, &config, &BTreeMap::new()).unwrap();
                super::Resolved {
                    schema: Some(&node::NPM),
                    rooted: None,
                    project,
                    choice,
                    config,
                    declared_env: plan.env.clone(),
                    plan,
                    decision: osdk_core::deps::state::Decision::Fresh,
                    unit: None,
                    native_lock: Some(NativeLockOwner {
                        root: root.to_path_buf(),
                        lock: Some(root.join("package-lock.json")),
                        inputs: Vec::new(),
                        inputs_complete: true,
                        status: NativeLockStatus::Checked,
                        reason: None,
                    }),
                    lock_path: root.join("osdk.lock"),
                    notes: Vec::new(),
                }
            })
            .collect();
        let single = super::unit_plan(&items, &super::ExecutionUnit::Single(1)).unwrap();
        assert_eq!(single.cwd, items[1].plan.cwd);
        assert_eq!(single.args, items[1].plan.args);
        let group = super::unit_plan(&items, &super::ExecutionUnit::Group(vec![1, 2])).unwrap();
        assert_eq!(group.cwd, root);
        assert_eq!(
            &group.args[items[1].plan.args.len()..],
            ["--workspace=packages/one", "--workspace=packages/two"]
        );
        let with_root = super::unit_plan(&items, &super::ExecutionUnit::Group(vec![0, 1])).unwrap();
        assert_eq!(with_root.cwd, root);
        assert_eq!(with_root.args, items[0].plan.args);
    }

    #[tokio::test]
    async fn run_unit_skips_a_fresh_nonshared_provider_before_preparing_tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dirs = osdk_core::dirs::Dirs {
            data: root.join("data"),
            cache: root.join("cache"),
            config: root.join("config"),
            store: root.join("store"),
            installs: root.join("installs"),
        };
        dirs.ensure().unwrap();
        let mut app = crate::app::App::from_parts(
            osdk_core::backend::Ctx {
                dirs,
                platform: osdk_core::platform::Platform::current(),
                config: osdk_core::config::Config::load_user(&root.join("config/osdk.toml"))
                    .unwrap(),
                client: osdk_core::http::client().unwrap(),
                cas: std::sync::Arc::new(osdk_core::store::Cas::new(root.join("store"))),
                show_progress: false,
            },
            osdk_core::Registry::new(),
            std::sync::Arc::new(crate::prompt::TerminalPrompt::new(true)),
            None,
            false,
        );
        let config = ProviderConfig {
            run: Some("missing-command".into()),
            ..Default::default()
        };
        let project = osdk_core::deps::detect_custom("fixture", root, &root.join("osdk.toml"));
        let choice = osdk_core::deps::select_installer(&project, &[]).unwrap();
        let plan = osdk_core::deps::plan_custom(&project, &config).unwrap();
        let mut items = vec![super::Resolved {
            schema: None,
            rooted: None,
            project,
            choice,
            config,
            declared_env: plan.env.clone(),
            plan,
            decision: osdk_core::deps::state::Decision::Fresh,
            unit: None,
            native_lock: None,
            lock_path: root.join("osdk.lock"),
            notes: Vec::new(),
        }];
        super::run_unit(
            &mut app,
            &mut items,
            &super::ExecutionUnit::Single(0),
            &super::auto_options(),
        )
        .await
        .unwrap();
        assert!(!app.ctx.dirs.cache.join("deps-install-locks").exists());
        assert!(!root.join("osdk.lock").exists());
        app.ctx.config.settings.precedence.tool_order = vec![osdk_core::config::ToolSource::System];
        assert!(
            super::run_unit(
                &mut app,
                &mut items,
                &super::ExecutionUnit::Single(0),
                &super::auto_options()
            )
            .await
            .is_err(),
            "system policy must not take the fresh early skip"
        );
        app.ctx.config.settings.precedence.tool_order = Vec::new();
        let mut forced = super::auto_options();
        forced.force = true;
        forced.no_install_tools = true;
        assert!(super::run_unit(
            &mut app,
            &mut items,
            &super::ExecutionUnit::Single(0),
            &forced
        )
        .await
        .is_err());
    }

    #[test]
    fn coordinated_npm_groups_follow_depends_between_roots() {
        fn item(
            root: &std::path::Path,
            relative: &str,
            owner: &str,
            needs: &[&str],
        ) -> super::Resolved {
            let project = DetectedProject {
                provider: "npm".into(),
                ecosystem: Ecosystem::Node,
                root: root.join(relative),
                manifest: root.join(relative).join("package.json"),
                native_lock: None,
                declared_manager: None,
            };
            let config = ProviderConfig {
                depends: needs.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            };
            let choice = InstallerChoice {
                provider: "npm".into(),
                origin: InstallerOrigin::Default,
                version: None,
            };
            let plan = osdk_core::deps::plan(&project, &choice, &config, &BTreeMap::new()).unwrap();
            super::Resolved {
                schema: None,
                rooted: Some((format!("//{relative}:npm"), "test".into())),
                project,
                choice,
                config,
                declared_env: plan.env.clone(),
                plan,
                decision: osdk_core::deps::state::Decision::Fresh,
                unit: None,
                native_lock: Some(NativeLockOwner {
                    root: root.join(owner),
                    lock: Some(root.join(owner).join("package-lock.json")),
                    inputs: Vec::new(),
                    inputs_complete: true,
                    status: NativeLockStatus::Checked,
                    reason: None,
                }),
                lock_path: std::env::temp_dir().join("test-osdk.lock"),
                notes: Vec::new(),
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // Two members of root `b` are interleaved with two members of root `a`.
        // `a1` needs a `b` member and `b2` needs a single `prep` project, so a
        // group can only run after the prerequisite unit, never at the position
        // of whichever member happens to come first.
        let resolved = vec![
            item(root, "packages/b1", "b", &[]),
            item(root, "packages/a1", "a", &["//packages/b1:npm"]),
            item(root, "packages/a2", "a", &[]),
            item(root, "prep", "prep", &[]),
            item(root, "packages/b2", "b", &["//prep:npm"]),
        ];
        let groups = BTreeMap::from([(root.join("a"), vec![1, 2]), (root.join("b"), vec![0, 4])]);
        let order: Vec<String> = super::plan_units(&resolved, &groups)
            .unwrap()
            .into_iter()
            .flat_map(|unit| unit.members())
            .map(|index| resolved[index].label())
            .collect();
        assert_eq!(
            order,
            [
                "//prep:npm",
                "//packages/b1:npm",
                "//packages/b2:npm",
                "//packages/a1:npm",
                "//packages/a2:npm",
            ]
        );
    }

    #[test]
    fn coordinated_npm_groups_reject_members_with_different_build_script_policy() {
        fn item(root: &std::path::Path, relative: &str, allow_scripts: bool) -> super::Resolved {
            let project = DetectedProject {
                provider: "npm".into(),
                ecosystem: Ecosystem::Node,
                root: root.join(relative),
                manifest: root.join(relative).join("package.json"),
                native_lock: None,
                declared_manager: None,
            };
            let config = ProviderConfig {
                allow_build_from_source: allow_scripts,
                ..Default::default()
            };
            let choice = InstallerChoice {
                provider: "npm".into(),
                origin: InstallerOrigin::Default,
                version: None,
            };
            let plan = osdk_core::deps::plan(&project, &choice, &config, &BTreeMap::new()).unwrap();
            super::Resolved {
                schema: None,
                rooted: Some((format!("//{relative}:npm"), "test".into())),
                project,
                choice,
                config,
                declared_env: plan.env.clone(),
                plan,
                decision: osdk_core::deps::state::Decision::Fresh,
                unit: None,
                native_lock: Some(NativeLockOwner {
                    root: root.to_path_buf(),
                    lock: Some(root.join("package-lock.json")),
                    inputs: Vec::new(),
                    inputs_complete: true,
                    status: NativeLockStatus::Checked,
                    reason: None,
                }),
                lock_path: std::env::temp_dir().join("test-osdk.lock"),
                notes: Vec::new(),
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mixed = vec![
            item(root, "packages/one", true),
            item(root, "packages/two", false),
        ];
        // The first member is never authoritative: either selection order sees
        // the build-script disagreement and refuses the combined command.
        for indices in [[0, 1], [1, 0]] {
            let error = super::ensure_group_settings_match(&mixed, &indices, root)
                .unwrap_err()
                .to_string();
            assert!(error.contains("disagree on"), "{error}");
            assert!(error.contains("allow_build_from_source"), "{error}");
        }
        let matched = vec![
            item(root, "packages/one", true),
            item(root, "packages/two", true),
        ];
        super::ensure_group_settings_match(&matched, &[0, 1], root).unwrap();
    }

    #[test]
    fn coordinated_npm_groups_reject_members_with_different_resolved_tools() {
        // `project_context` only carries the declared tool config. A native file
        // such as `.nvmrc` resolves into `project_tools` instead, so a group
        // whose members pin different Node versions must be refused even though
        // their declared config and install plan are identical.
        fn item(root: &std::path::Path, relative: &str, node: &str) -> super::Resolved {
            let project = DetectedProject {
                provider: "npm".into(),
                ecosystem: Ecosystem::Node,
                root: root.join(relative),
                manifest: root.join(relative).join("package.json"),
                native_lock: None,
                declared_manager: None,
            };
            let mut config = ProviderConfig {
                allow_build_from_source: true,
                ..Default::default()
            };
            config.project_tools.insert("node".into(), node.into());
            let choice = InstallerChoice {
                provider: "npm".into(),
                origin: InstallerOrigin::Default,
                version: None,
            };
            let plan = osdk_core::deps::plan(&project, &choice, &config, &BTreeMap::new()).unwrap();
            super::Resolved {
                schema: None,
                rooted: Some((format!("//{relative}:npm"), "test".into())),
                project,
                choice,
                config,
                declared_env: plan.env.clone(),
                plan,
                decision: osdk_core::deps::state::Decision::Fresh,
                unit: None,
                native_lock: Some(NativeLockOwner {
                    root: root.to_path_buf(),
                    lock: Some(root.join("package-lock.json")),
                    inputs: Vec::new(),
                    inputs_complete: true,
                    status: NativeLockStatus::Checked,
                    reason: None,
                }),
                lock_path: std::env::temp_dir().join("test-osdk.lock"),
                notes: Vec::new(),
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mixed = vec![
            item(root, "packages/one", "24.19.0"),
            item(root, "packages/two", "22.14.0"),
        ];
        for indices in [[0, 1], [1, 0]] {
            let error = super::ensure_group_settings_match(&mixed, &indices, root)
                .unwrap_err()
                .to_string();
            assert!(error.contains("disagree on"), "{error}");
            assert!(error.contains("resolved tools"), "{error}");
        }
        let matched = vec![
            item(root, "packages/one", "22.14.0"),
            item(root, "packages/two", "22.14.0"),
        ];
        super::ensure_group_settings_match(&matched, &[0, 1], root).unwrap();
    }

    #[test]
    fn dependency_order_waits_for_the_matching_project() {
        fn item(
            root: &std::path::Path,
            relative: &str,
            provider: &str,
            needs: &[&str],
        ) -> super::Resolved {
            let project = osdk_core::deps::detect_custom(
                provider,
                &root.join(relative),
                &root.join("osdk.toml"),
            );
            let config = ProviderConfig {
                run: Some("command".into()),
                depends: needs.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            };
            let choice = osdk_core::deps::select_installer(&project, &[]).unwrap();
            let plan = osdk_core::deps::plan_custom(&project, &config).unwrap();
            super::Resolved {
                schema: None,
                rooted: Some((format!("//{relative}:{provider}"), "test".into())),
                project,
                choice,
                config,
                declared_env: plan.env.clone(),
                plan,
                decision: osdk_core::deps::state::Decision::Fresh,
                unit: None,
                native_lock: None,
                lock_path: std::env::temp_dir().join("test-osdk.lock"),
                notes: Vec::new(),
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut items = vec![
            item(root, "a", "consume", &["produce"]),
            item(root, "b", "produce", &[]),
            item(root, "a", "produce", &["prepare"]),
            item(root, "a", "prepare", &[]),
        ];
        super::order_by_depends(&mut items).unwrap();
        assert_eq!(
            items.iter().map(super::Resolved::label).collect::<Vec<_>>(),
            ["//b:produce", "//a:prepare", "//a:produce", "//a:consume"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn deps_timeout_stops_a_real_command() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "sleep 10"]);
        let start = std::time::Instant::now();
        let error =
            super::run_bounded(command, Some(std::time::Duration::from_millis(100))).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn npm_prefix_accepts_only_the_planned_directory() {
        let temp = tempfile::Builder::new()
            .prefix("npm workspace 空格 ")
            .tempdir()
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let local = dunce::simplified(&root).display().to_string();
        for ending in ["", "\n", "\r\n"] {
            assert!(super::npm_prefix_matches(
                format!("{local}{ending}").as_bytes(),
                &root
            ));
        }
        for invalid in [
            "",
            ".",
            "relative",
            "\n",
            &format!("{local}\nother"),
            &format!("{local}/child"),
        ] {
            assert!(!super::npm_prefix_matches(invalid.as_bytes(), &root));
        }
        assert!(!super::npm_prefix_matches(b"\xff", &root));
    }

    #[cfg(unix)]
    #[test]
    fn npm_prefix_refuses_failed_or_slow_wrappers_without_printing_their_output() {
        let root = std::env::current_dir().unwrap();
        for script in ["echo secret; exit 1", "echo secret", "sleep 10"] {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", script]);
            let error = super::check_npm_prefix(
                command,
                &root,
                Some(std::time::Duration::from_millis(120)),
            )
            .unwrap_err();
            assert!(!error.to_string().contains("secret"));
            assert_eq!(
                error.to_string().contains("timed out"),
                script.starts_with("sleep")
            );
        }
    }

    #[test]
    fn explicit_empty_sources_and_outputs_do_not_fall_back() {
        let config = ProviderConfig {
            sources_explicit: true,
            outputs_explicit: true,
            ..Default::default()
        };
        assert!(super::effective_sources(Some(&node::NPM), &config).is_empty());
        assert!(super::effective_outputs(Some(&node::NPM), &config).is_empty());
    }

    /// The install fingerprint and `--verify` must judge the environment npm
    /// actually receives: the process environment first, the plan's declared
    /// `[deps].env` on top. An inherited `NODE_ENV=production` therefore reaches
    /// the policy, a declared empty value overrides it without dropping the key,
    /// and a declared home directory moves the user `.npmrc` npm reads.
    #[test]
    fn npm_policy_environment_inherits_then_overlays_the_plan() {
        let inherited = vec![
            ("NODE_ENV".to_string(), "production".to_string()),
            ("npm_config_omit".to_string(), "dev".to_string()),
            ("HOME".to_string(), "/inherited/home".to_string()),
            ("UNRELATED".to_string(), "ignored".to_string()),
        ];
        let plan = std::collections::BTreeMap::from([
            ("npm_config_omit".to_string(), String::new()),
            ("HOME".to_string(), "/declared/home".to_string()),
        ]);
        let env = super::effective_npm_environment(inherited.into_iter(), &plan);
        assert_eq!(env.get("NODE_ENV").map(String::as_str), Some("production"));
        assert_eq!(env.get("npm_config_omit").map(String::as_str), Some(""));
        assert_eq!(env.get("HOME").map(String::as_str), Some("/declared/home"));
        assert!(!env.contains_key("UNRELATED"));

        let declared = BTreeMap::from([("Node_Env".to_owned(), String::new())]);
        let inherited = [("NODE_ENV".to_owned(), "production".to_owned())];
        let env = super::effective_npm_environment(inherited.into_iter(), &declared);
        assert_eq!(
            env["NODE_ENV"],
            if cfg!(windows) { "" } else { "production" }
        );
    }

    /// The child's `npm ci` gets `plan.env` over the inherited environment. The
    /// install policy must apply the same priority: a declared key wins even
    /// when its value is empty, and an inherited value is used only when the
    /// plan says nothing.
    #[test]
    fn npm_install_policy_uses_the_declared_value_over_the_inherited_one() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path();
        let plan = |env: BTreeMap<String, String>| npm_plan(owner, env);

        // Inherited `omit=dev`, declared empty string: npm sees an empty omit
        // and installs devDependencies.
        let inherited = vec![("npm_config_omit".to_string(), "dev".to_string())];
        let policy = super::npm_install_policy_with(
            inherited.clone().into_iter(),
            &plan(BTreeMap::from([("npm_config_omit".into(), String::new())])),
            owner,
        );
        assert!(!policy.omits_dev());

        // No inherited value, declared `dev`: devDependencies are omitted.
        let policy = super::npm_install_policy_with(
            std::iter::empty(),
            &plan(BTreeMap::from([("npm_config_omit".into(), "dev".into())])),
            owner,
        );
        assert!(policy.omits_dev());
    }

    #[test]
    fn relative_npm_config_locations_are_anchored_where_the_plan_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("apps/one")).unwrap();
        std::fs::write(root.join("apps/policy.npmrc"), "omit=dev\n").unwrap();
        let cwd = root.join("apps/one");

        let mut env = BTreeMap::from([
            (
                "npm_config_userconfig".to_string(),
                "../policy.npmrc".to_string(),
            ),
            ("HOME".to_string(), "../home".to_string()),
            ("npm_config_omit".to_string(), "dev".to_string()),
            (
                "npm_config_registry".to_string(),
                "https://example.test/".to_string(),
            ),
            ("EMPTY".to_string(), String::new()),
        ]);
        super::anchor_npm_config_paths(&cwd, &mut env, std::iter::empty());
        // An existing file is its real path; a missing one keeps the normalized
        // joined path. Values that are not relative locations are left alone.
        assert_eq!(
            env["npm_config_userconfig"],
            dunce::canonicalize(root.join("apps/policy.npmrc"))
                .unwrap()
                .to_string_lossy()
        );
        assert_eq!(std::path::Path::new(&env["HOME"]), root.join("apps/home"));
        assert_eq!(env["npm_config_omit"], "dev");
        assert_eq!(env["npm_config_registry"], "https://example.test/");
        assert_eq!(env["EMPTY"], "");

        let inherited = [(
            "NPM_CONFIG_USERCONFIG".to_string(),
            "../policy.npmrc".to_string(),
        )];
        let mut inherited_only = BTreeMap::new();
        super::anchor_npm_config_paths(&cwd, &mut inherited_only, inherited.clone().into_iter());
        assert_eq!(
            inherited_only["npm_config_userconfig"],
            env["npm_config_userconfig"]
        );
        let mut cleared = BTreeMap::from([("npm_config_userconfig".to_string(), String::new())]);
        super::anchor_npm_config_paths(&cwd, &mut cleared, inherited.into_iter());
        assert_eq!(cleared["npm_config_userconfig"], "");

        // Two spellings of one file must compare equal, and an absolute value
        // must pass through unchanged.
        let mut spelled = BTreeMap::from([(
            "NPM_CONFIG_USERCONFIG".to_string(),
            ".././policy.npmrc".to_string(),
        )]);
        super::anchor_npm_config_paths(&cwd, &mut spelled, std::iter::empty());
        assert_eq!(spelled, inherited_only);
        let mut duplicates = BTreeMap::from([
            (
                "NPM_CONFIG_USERCONFIG".to_owned(),
                "../other.npmrc".to_owned(),
            ),
            (
                "npm_config_userconfig".to_owned(),
                "../policy.npmrc".to_owned(),
            ),
        ]);
        super::anchor_npm_config_paths(&cwd, &mut duplicates, std::iter::empty());
        assert_eq!(duplicates, inherited_only);
        let absolute = root.join("apps/policy.npmrc");
        let mut kept = BTreeMap::from([(
            "npm_config_userconfig".to_string(),
            absolute.to_string_lossy().into_owned(),
        )]);
        super::anchor_npm_config_paths(&cwd, &mut kept, std::iter::empty());
        assert_eq!(kept["npm_config_userconfig"], absolute.to_string_lossy());
    }

    #[test]
    fn coordinated_npm_groups_compare_members_by_the_config_file_each_one_reads() {
        fn item(root: &std::path::Path, relative: &str, userconfig: &str) -> super::Resolved {
            let project = DetectedProject {
                provider: "npm".into(),
                ecosystem: Ecosystem::Node,
                root: root.join(relative),
                manifest: root.join(relative).join("package.json"),
                native_lock: None,
                declared_manager: None,
            };
            let mut config = ProviderConfig::default();
            config
                .env
                .insert("npm_config_userconfig".into(), userconfig.into());
            let choice = InstallerChoice {
                provider: "npm".into(),
                origin: InstallerOrigin::Default,
                version: None,
            };
            let mut plan =
                osdk_core::deps::plan(&project, &choice, &config, &BTreeMap::new()).unwrap();
            // `plan_project` anchors a member's plan where the npm child runs.
            super::anchor_npm_config_paths(&plan.cwd, &mut plan.env, std::iter::empty());
            super::Resolved {
                schema: None,
                rooted: Some((format!("//{relative}:npm"), "test".into())),
                project,
                choice,
                config,
                declared_env: plan.env.clone(),
                plan,
                decision: osdk_core::deps::state::Decision::Fresh,
                unit: None,
                native_lock: Some(NativeLockOwner {
                    root: root.to_path_buf(),
                    lock: Some(root.join("package-lock.json")),
                    inputs: Vec::new(),
                    inputs_complete: true,
                    status: NativeLockStatus::Checked,
                    reason: None,
                }),
                lock_path: std::env::temp_dir().join("test-osdk.lock"),
                notes: Vec::new(),
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // The same declared value names a different file from each member.
        let split = vec![
            item(root, "apps/one", "../policy.npmrc"),
            item(root, "packages/two", "../policy.npmrc"),
        ];
        for indices in [[0, 1], [1, 0]] {
            let error = super::ensure_group_settings_match(&split, &indices, root)
                .unwrap_err()
                .to_string();
            assert!(error.contains("npm config location"), "{error}");
            let shown = error.replace('\\', "/");
            assert!(shown.contains("apps/policy.npmrc"), "{error}");
            assert!(shown.contains("packages/policy.npmrc"), "{error}");
        }
        // Different values that reach the same file can be installed together.
        let merged = vec![
            item(root, "apps/one", "../policy.npmrc"),
            item(root, "packages/two", "../../apps/policy.npmrc"),
        ];
        for indices in [[0, 1], [1, 0]] {
            super::ensure_group_settings_match(&merged, &indices, root).unwrap();
        }
        // Absolute locations under two spellings of the key are one setting.
        let absolute = root.join("apps/policy.npmrc");
        let shown = |key: &str| (key.to_string(), absolute.to_string_lossy().into_owned());
        let mut aliased = vec![
            item(root, "apps/one", &absolute.to_string_lossy()),
            item(root, "packages/two", &absolute.to_string_lossy()),
        ];
        aliased[1].declared_env = BTreeMap::from([shown("NPM_CONFIG_USERCONFIG")]);
        aliased[1].plan.env = aliased[1].declared_env.clone();
        for indices in [[0, 1], [1, 0]] {
            super::ensure_group_settings_match(&aliased, &indices, root).unwrap();
        }
    }

    /// `npm_config_userconfig` and `HOME` locate the user `.npmrc`, so they must
    /// be resolved from the same effective environment as the policy itself. A
    /// declared override that points at a config without `omit=dev` must not be
    /// judged by the inherited file.
    #[test]
    fn npm_config_files_follow_the_effective_environment() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("owner");
        std::fs::create_dir_all(&owner).unwrap();
        let inherited_rc = temp.path().join("inherited.npmrc");
        std::fs::write(&inherited_rc, "omit=dev\n").unwrap();
        let declared_rc = temp.path().join("declared.npmrc");
        std::fs::write(&declared_rc, "").unwrap();
        let inherited_userconfig = vec![(
            "npm_config_userconfig".to_string(),
            inherited_rc.to_string_lossy().into_owned(),
        )];

        // Inherited omit=dev, declared empty config: the declared path wins.
        let plan = npm_plan(
            &owner,
            BTreeMap::from([(
                "npm_config_userconfig".to_string(),
                declared_rc.to_string_lossy().into_owned(),
            )]),
        );
        let policy =
            super::npm_install_policy_with(inherited_userconfig.clone().into_iter(), &plan, &owner);
        assert!(
            !policy.omits_dev(),
            "the declared userconfig must replace the inherited one"
        );

        // The reverse: inherited config is empty, declared one omits dev.
        std::fs::write(&inherited_rc, "").unwrap();
        std::fs::write(&declared_rc, "omit=dev\n").unwrap();
        let policy =
            super::npm_install_policy_with(inherited_userconfig.into_iter(), &plan, &owner);
        assert!(
            policy.omits_dev(),
            "the declared userconfig must be the one npm reads"
        );

        // The default `$HOME/.npmrc` moves with a declared HOME as well.
        let inherited_home = temp.path().join("inherited-home");
        std::fs::create_dir_all(&inherited_home).unwrap();
        std::fs::write(inherited_home.join(".npmrc"), "omit=dev\n").unwrap();
        let declared_home = temp.path().join("declared-home");
        std::fs::create_dir_all(&declared_home).unwrap();
        let plan = npm_plan(
            &owner,
            BTreeMap::from([(
                "HOME".to_string(),
                declared_home.to_string_lossy().into_owned(),
            )]),
        );
        let policy = super::npm_install_policy_with(
            std::iter::once((
                "HOME".to_string(),
                inherited_home.to_string_lossy().into_owned(),
            )),
            &plan,
            &owner,
        );
        assert!(
            !policy.omits_dev(),
            "the declared HOME must replace the inherited one"
        );
    }

    /// npm resolves a relative `npm_config_userconfig` (and a relative `HOME`)
    /// against its own working directory, which is the plan's `cwd`: a member
    /// directory when the member is selected from somewhere else. The policy
    /// must read that file, not the one the osdk process cwd happens to reach.
    #[test]
    fn npm_config_files_resolve_relative_paths_against_the_plan_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("owner");
        let member = owner.join("packages/one");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(owner.join("policy.npmrc"), "omit=dev\n").unwrap();

        let plan = npm_plan(
            &member,
            BTreeMap::from([(
                "npm_config_userconfig".to_string(),
                "../../policy.npmrc".to_string(),
            )]),
        );
        let policy = super::npm_install_policy_with(std::iter::empty(), &plan, &owner);
        assert!(
            policy.omits_dev(),
            "the userconfig must be read relative to the member npm runs in"
        );

        std::fs::create_dir_all(owner.join("home")).unwrap();
        std::fs::write(owner.join("home/.npmrc"), "omit=dev\n").unwrap();
        let plan = npm_plan(
            &member,
            BTreeMap::from([("HOME".to_string(), "../../home".to_string())]),
        );
        let policy = super::npm_install_policy_with(std::iter::empty(), &plan, &owner);
        assert!(
            policy.omits_dev(),
            "a relative HOME must be anchored the same way"
        );
    }

    /// npm reads `npm_config_*` case-insensitively, so the inherited uppercase
    /// spelling and the declared lowercase one are the same setting. The plan
    /// must win no matter which side used which case, and the inherited alias
    /// must not survive into the effective map where a map-order lookup could
    /// pick it.
    #[test]
    fn npm_config_case_aliases_collapse_with_the_declared_value_winning() {
        let plan = BTreeMap::from([(
            "npm_config_userconfig".to_string(),
            "/declared.npmrc".to_string(),
        )]);
        let inherited = vec![(
            "NPM_CONFIG_USERCONFIG".to_string(),
            "/inherited.npmrc".to_string(),
        )];
        let env = super::effective_npm_environment(inherited.into_iter(), &plan);
        assert_eq!(
            env.get("npm_config_userconfig").map(String::as_str),
            Some("/declared.npmrc")
        );
        assert!(
            !env.contains_key("NPM_CONFIG_USERCONFIG"),
            "the inherited alias must not survive beside the declared key"
        );

        // Reverse: inherited lowercase, declared uppercase.
        let plan = BTreeMap::from([(
            "NPM_CONFIG_USERCONFIG".to_string(),
            "/declared.npmrc".to_string(),
        )]);
        let inherited = vec![(
            "npm_config_userconfig".to_string(),
            "/inherited.npmrc".to_string(),
        )];
        let env = super::effective_npm_environment(inherited.into_iter(), &plan);
        assert_eq!(
            env.get("npm_config_userconfig").map(String::as_str),
            Some("/declared.npmrc")
        );
    }

    /// The same alias rule must decide which `.npmrc` file the policy reads:
    /// an inherited uppercase `NPM_CONFIG_USERCONFIG` cannot shadow a declared
    /// lowercase `npm_config_userconfig`, and the reverse must also work.
    #[test]
    fn npm_config_case_aliases_choose_the_declared_userconfig_file() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("owner");
        std::fs::create_dir_all(&owner).unwrap();
        let inherited_rc = temp.path().join("inherited.npmrc");
        std::fs::write(&inherited_rc, "omit=dev\n").unwrap();
        let declared_rc = temp.path().join("declared.npmrc");
        std::fs::write(&declared_rc, "").unwrap();

        // Inherited uppercase, declared lowercase: the declared file is read.
        let plan = npm_plan(
            &owner,
            BTreeMap::from([(
                "npm_config_userconfig".to_string(),
                declared_rc.to_string_lossy().into_owned(),
            )]),
        );
        let policy = super::npm_install_policy_with(
            std::iter::once((
                "NPM_CONFIG_USERCONFIG".to_string(),
                inherited_rc.to_string_lossy().into_owned(),
            )),
            &plan,
            &owner,
        );
        assert!(
            !policy.omits_dev(),
            "the declared lowercase userconfig must win over the inherited uppercase one"
        );

        // Reverse: inherited lowercase, declared uppercase.
        std::fs::write(&inherited_rc, "").unwrap();
        std::fs::write(&declared_rc, "omit=dev\n").unwrap();
        let plan = npm_plan(
            &owner,
            BTreeMap::from([(
                "NPM_CONFIG_USERCONFIG".to_string(),
                declared_rc.to_string_lossy().into_owned(),
            )]),
        );
        let policy = super::npm_install_policy_with(
            std::iter::once((
                "npm_config_userconfig".to_string(),
                inherited_rc.to_string_lossy().into_owned(),
            )),
            &plan,
            &owner,
        );
        assert!(
            policy.omits_dev(),
            "the declared uppercase userconfig must win over the inherited lowercase one"
        );
    }

    /// The child must not receive both spellings of one setting: npm's
    /// case-insensitive loader would pick whichever happens to be last in
    /// `environ`. Only the inherited alias the plan overrides is dropped; an
    /// exact match is left for `envs` to override and unrelated keys survive.
    #[test]
    fn the_child_drops_the_inherited_alias_the_plan_overrides() {
        let inherited = std::collections::BTreeMap::from([
            (
                OsString::from("NPM_CONFIG_USERCONFIG"),
                OsString::from("/inherited"),
            ),
            (OsString::from("npm_config_cache"), OsString::from("/cache")),
            (OsString::from("UNRELATED"), OsString::from("kept")),
        ]);
        let plan = BTreeMap::from([
            ("npm_config_userconfig".to_string(), "/declared".to_string()),
            ("npm_config_cache".to_string(), "/new-cache".to_string()),
        ]);
        let shadowed = super::shadowed_npm_config_keys(&inherited, &plan);
        assert_eq!(shadowed, vec![OsString::from("NPM_CONFIG_USERCONFIG")]);
    }

    /// Windows launcher suffixes are execution details and must never enter the
    /// command identity persisted in a cross-platform project lock.
    #[test]
    fn dependency_command_identity_is_platform_neutral() {
        let project = DetectedProject {
            provider: "bun".into(),
            ecosystem: Ecosystem::Node,
            root: PathBuf::from("project"),
            manifest: PathBuf::from("project/package.json"),
            native_lock: Some(PathBuf::from("project/bun.lock")),
            declared_manager: None,
        };
        let choice = InstallerChoice {
            provider: "bun".into(),
            origin: InstallerOrigin::Default,
            version: Some("1.4.0".into()),
        };
        let plan = node::plan(
            &project,
            &choice,
            &ProviderConfig::default(),
            &BTreeMap::new(),
        )
        .unwrap();

        assert_eq!(plan.program_candidates[0], "bun.exe");
        assert_eq!(
            command_line(&plan),
            "bun install --frozen-lockfile --ignore-scripts"
        );
    }

    #[test]
    fn deps_child_env_carries_tool_caches_under_the_project_env() {
        let tool = |id: &str, env: &[(&str, &str)]| ReadyTool {
            id: id.into(),
            version: "1".into(),
            role: ToolRole::Installer,
            bin_dirs: Vec::new(),
            system: None,
            env: env
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        };
        let tools = [
            tool(
                "pnpm",
                &[
                    ("pnpm_config_store_dir", "/managed/pnpm-store"),
                    ("PNPM_HOME", "/managed/pnpm"),
                    ("PATH", "/must/not/replace/the/built/path"),
                ],
            ),
            tool("node", &[("npm_config_cache", "/managed/npm")]),
        ];
        let plan_env = BTreeMap::from([("PNPM_HOME".to_string(), "/project/choice".to_string())]);

        let env = child_env(&plan_env, &tools);
        assert_eq!(env["pnpm_config_store_dir"], "/managed/pnpm-store");
        assert_eq!(env["npm_config_cache"], "/managed/npm");
        assert_eq!(env["PNPM_HOME"], "/project/choice");
        assert!(!env.contains_key("PATH"), "{env:?}");
    }

    #[test]
    fn dependency_program_selection_uses_host_launchers() {
        let temp = tempfile::tempdir().unwrap();
        let project = DetectedProject {
            provider: "yarn".into(),
            ecosystem: Ecosystem::Node,
            root: temp.path().to_path_buf(),
            manifest: temp.path().join("package.json"),
            native_lock: None,
            declared_manager: None,
        };
        let choice = InstallerChoice {
            provider: "yarn".into(),
            origin: InstallerOrigin::Default,
            version: Some("1.22.22".into()),
        };
        let plan = node::plan(
            &project,
            &choice,
            &ProviderConfig::default(),
            &BTreeMap::new(),
        )
        .unwrap();
        for name in ["yarn", "yarn.cmd"] {
            std::fs::write(temp.path().join(name), "fixture").unwrap();
        }
        let tools = vec![ReadyTool {
            id: "yarn".into(),
            version: "1.22.22".into(),
            role: ToolRole::Installer,
            bin_dirs: vec![temp.path().to_path_buf()],
            system: None,
            env: BTreeMap::new(),
        }];
        let expected = if cfg!(windows) { "yarn.cmd" } else { "yarn" };
        assert_eq!(
            resolve_program(&plan, &tools),
            Some(temp.path().join(expected))
        );
        #[cfg(not(windows))]
        {
            std::fs::remove_file(temp.path().join("yarn")).unwrap();
            assert_eq!(resolve_program(&plan, &tools), None);
        }
    }

    /// The automatic path must never trigger the deep verification scan.
    ///
    /// This test exists because its absence was caught by mutation: setting
    /// `verify: true` in the auto path left the entire suite green, which means the
    /// most expensive promise in the feature had nothing holding it. `--verify`
    /// stays an explicit request.
    #[test]
    fn the_auto_path_checks_freshness_and_never_scans_deeply() {
        let options = auto_options();
        assert!(
            !options.verify,
            "an automatic run must not pay for the receipt scan"
        );
        assert!(
            !options.force,
            "an automatic run must respect freshness rather than override it"
        );
    }

    /// Automatic runs are narrowed to providers that opted in; explicit ones are not.
    #[test]
    fn only_the_auto_path_filters_on_the_auto_flag() {
        assert!(
            auto_options().auto_only,
            "`auto = false` must exclude a provider from automatic runs"
        );
    }

    /// An automatic run may acquire a missing package manager.
    ///
    /// Pinned because the opposite is a defensible-looking choice that would break
    /// the feature's whole point: a project declaring pnpm would then fail on a
    /// machine without it, in the one code path meant to make things just work.
    #[test]
    fn an_automatic_run_may_acquire_a_missing_package_manager() {
        assert!(!auto_options().no_install_tools);
    }

    /// A member's effective lock replaces the provider's default lock entry.
    ///
    /// The member rarely has the lock beside it; keeping the default
    /// `package-lock.json` would leave an absent file in the tracked set while
    /// the root lock that npm actually consumes went unhashed, so a changed
    /// root lock would still read as fresh.
    #[test]
    fn owner_inputs_replace_the_default_lock_with_the_effective_root_lock() {
        let root = PathBuf::from("/repo");
        let owner = NativeLockOwner {
            root: root.clone(),
            lock: Some(root.join("package-lock.json")),
            inputs: vec![root.join("package.json"), root.join("package-lock.json")],
            inputs_complete: true,
            status: NativeLockStatus::Checked,
            reason: None,
        };
        let config = ProviderConfig::default();
        // An override command has no built-in lock owner. Its default
        // fingerprint must cover either local npm lock.
        let defaults = tracked_sources(Some(&node::NPM), &config, None, None);
        assert_eq!(
            defaults,
            ["npm-shrinkwrap.json", "package-lock.json", "package.json"]
        );
        let sources = tracked_sources(
            osdk_core::deps::provider_schema("npm"),
            &config,
            None,
            Some(&owner),
        );
        assert!(
            sources.iter().any(|source| source == "package.json"),
            "{sources:?}"
        );
        assert!(
            !sources
                .iter()
                .any(|source| node::NPM.native_locks.contains(&source.as_str())),
            "the member's absent lock must not stay tracked: {sources:?}"
        );
        assert!(
            sources.contains(&root.join("package.json").to_string_lossy().into_owned()),
            "{sources:?}"
        );
        assert!(
            sources.contains(
                &root
                    .join("package-lock.json")
                    .to_string_lossy()
                    .into_owned()
            ),
            "{sources:?}"
        );

        // Cargo keeps the same result: the schema's native locks are dropped
        // and the owner's absolute inputs added.
        let cargo = NativeLockOwner {
            root: root.clone(),
            lock: Some(root.join("Cargo.lock")),
            inputs: vec![root.join("Cargo.toml"), root.join("Cargo.lock")],
            inputs_complete: true,
            status: NativeLockStatus::Checked,
            reason: None,
        };
        let sources = tracked_sources(
            osdk_core::deps::provider_schema("cargo"),
            &config,
            None,
            Some(&cargo),
        );
        assert!(
            !sources.iter().any(|source| source == "Cargo.lock"),
            "{sources:?}"
        );
        assert!(
            sources.contains(&root.join("Cargo.lock").to_string_lossy().into_owned()),
            "{sources:?}"
        );
    }
}
