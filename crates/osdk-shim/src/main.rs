//! `osdk-shim`: the tiny launcher every shim points at.
//!
//! It learns which tool to run from `argv[0]` (the shim's own name), resolves
//! the active version for the current directory (walking up config files), then
//! `exec`s the real binary from that version's install dir. Ordinary tools stay
//! on a synchronous hot path; dependency-fetching package-manager commands
//! create a short-lived current-thread runtime for a fresh registry preflight.

mod resolution;

use std::cell::LazyCell;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use osdk_core::backend::registry::Registry;
use osdk_core::backend::{Backend, Ctx};
use osdk_core::config::Config;
use osdk_core::dirs::Dirs;
use osdk_core::execution;
use osdk_core::inventory::ScanReport;
use osdk_core::package_registry::{manager_for_command, PackageManager};
use osdk_core::platform::Platform;
use osdk_core::version::resolver::resolve_active_config;
use osdk_core::version::{ToolVersion, VersionSpec};

// The shim resolves and execs already-installed tools; it never installs. Its
// whole size advantage comes from `osdk-core` being compiled without the
// `install` feature, which drops the download pipeline and sigstore
// verification (measured 7.38 MB -> 3.18 MB).
//
// Cargo unifies features across a single `cargo build --workspace`, which
// re-enables `install` for this binary and silently gives back the saving with a
// perfectly working executable and no warning. Fail the build instead.
// Only release builds ship, so only they are checked; this keeps
// `cargo check/test/clippy --workspace` usable during development.
#[cfg(not(debug_assertions))]
const _: () = assert!(
    !osdk_core::INSTALL_PATH_LINKED,
    "osdk-shim was built with osdk-core's `install` feature enabled, which links \
     the download pipeline and sigstore verification into the shim and roughly \
     doubles its size. This is usually Cargo feature unification from building \
     several workspace members at once: build the shim in its own invocation \
     (`cargo build -p osdk-shim`) rather than with `--workspace`."
);

fn main() {
    let code = real_main();
    std::process::exit(code);
}

fn real_main() -> i32 {
    let mut args: Vec<_> = std::env::args_os().collect();
    let lang = osdk_core::i18n::detect(None, |key| std::env::var(key).ok());
    osdk_core::i18n::set_lang(lang);
    // The tool name is argv[0]'s basename (e.g. the shim named "node"), unless
    // invoked directly as "osdk-shim <tool> <args...>" (windows .cmd wrapper).
    // Answer self-identification before touching any state. These need no
    // config, no registry and no inventory, and must keep working when the tree
    // is in a state this build cannot read -- otherwise the one command that
    // reveals which shim build is installed is unavailable exactly when a
    // version mismatch is the thing being diagnosed (docs/bugs/007).
    if is_direct_invocation(&args)
        && args
            .get(1)
            .is_some_and(|arg| arg == "--version" || arg == "-V")
    {
        println!("osdk-shim {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    let resolve_only =
        is_direct_invocation(&args) && args.get(1).is_some_and(|arg| arg == "--resolve-json");
    if resolve_only {
        // This flag is reserved for direct invocation, never consumed from a normal tool shim.
        if args.len() != 3 || !args[2].to_str().is_some_and(resolution::valid_name) {
            eprintln!("Usage: osdk-shim --resolve-json <command>");
            return 2;
        }
        args.remove(1);
    }
    let (tool_name, native_args) = parse_invocation(&args);
    let forward_args = LazyCell::new(|| {
        native_args
            .iter()
            .map(|arg| {
                arg.to_str()
                    .expect("tool argument must be Unicode")
                    .to_owned()
            })
            .collect::<Vec<_>>()
    });
    let tool_name = match tool_name {
        Some(t) => t,
        None => {
            eprintln!("osdk-shim: could not determine tool name from argv[0]");
            return 1;
        }
    };
    let dirs = match Dirs::resolve() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("osdk-shim: {e}");
            return 1;
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Err(error) = ensure_project_config_trusted(&dirs, &cwd) {
        eprintln!("osdk-shim: {error}");
        return 1;
    }
    let config = match Config::load(&dirs.user_config_file(), &cwd) {
        Ok(config) => config,
        Err(error) => {
            // A malformed configuration may contain execution-affecting
            // registry policy. Silently replacing it with public defaults
            // would make the shim behave differently from `osdk exec` and
            // could send requests to an unintended endpoint.
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    };
    if std::env::var_os("OSDK_LANG").is_none() {
        if let Some(lang) = config
            .settings
            .lang
            .as_deref()
            .and_then(osdk_core::i18n::Lang::parse)
        {
            osdk_core::i18n::set_lang(lang);
        }
    }

    let registry = match Registry::load(&dirs) {
        Ok(registry) => registry,
        Err(e) => {
            eprintln!("osdk-shim: {e}");
            return 1;
        }
    };

    // Build the (sync) context up front; needed to resolve which backend owns
    // this tool name by scanning installed bin names.
    let platform = Platform::current();
    let tools = config.tools.clone();
    let idiomatic_probe_cwd = cwd.clone();
    let ctx = make_ctx(dirs.clone(), platform, config);
    // Tolerant, not fail-closed: this scan only answers "which backend owns
    // this tool name", so one unreadable manifest elsewhere in the tree must
    // not deny service to every tool. Under the fail-closed default a single
    // conda install carrying an option this build does not know about made the
    // shim refuse *everything* -- `cargo`, `node`, even `osdk-shim --version`
    // -- and since rebuilding the shim needs `cargo`, the failure locked the
    // user out of its own fix. See docs/bugs/007.
    //
    // This weakens no guarantee. The scan was never what made an install
    // trustworthy: whatever is actually about to run still goes through
    // `validated_dynamic_install`, which re-reads that manifest and re-checks
    // identity, completion marker and provider evidence by itself. A damaged or
    // unrecognized neighbour is skipped, never silently executed.
    let dynamic_report = match osdk_core::shim::scan_dynamic_installs_tolerant(&ctx) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    };

    let system_enabled = execution::enabled(&ctx);
    let claimants = LazyCell::new(|| {
        shim_claimants(
            &registry,
            &ctx,
            &idiomatic_probe_cwd,
            &tool_name,
            system_enabled,
        )
    });
    let global = LazyCell::new(|| global_command_for_name(&registry, &ctx, &cwd, &tool_name));
    let dynamic_owner = LazyCell::new(|| has_dynamic_shim_owner(&ctx, &dynamic_report, &tool_name));
    let npm_runtime_global = LazyCell::new(|| {
        global
            .as_ref()
            .filter(|command| command.preferred_backend.is_some() && !*dynamic_owner)
    });
    let host_owner = LazyCell::new(|| {
        if system_enabled {
            return None;
        }
        let (owner, unambiguous) =
            select_shim_owner(&tool_name, claimants.iter().map(|claim| &claim.backend))?;
        if !unambiguous {
            return None;
        }
        if global.is_some() || *dynamic_owner {
            return None;
        }
        Some(owner)
    });

    let backend = owning_backend(
        &registry,
        &ctx,
        &idiomatic_probe_cwd,
        &tool_name,
        &dynamic_report,
        || installed_shim_owner(&tool_name, &claimants),
    )
    .or_else(|| {
        // A leftover companion shim still has to check the selected version
        // before using the global launcher, even if no installation ships it.
        registry.get((*npm_runtime_global)?.preferred_backend?).ok()
    });
    let backend = match backend {
        Some(backend) => backend,
        None => {
            // A native global bin is not a registered tool version.
            if let Some(command) = global
                .as_ref()
                .filter(|command| command.preferred_backend.is_none())
            {
                return exec_global_command(
                    &ctx,
                    &registry,
                    &tools,
                    command,
                    &forward_args,
                    resolve_only,
                );
            }
            if let Some((request, version)) =
                configured_dynamic_request_for_bin(&registry, &ctx, &tool_name, &dynamic_report)
            {
                if let Err(error) = osdk_core::shim::validated_dynamic_install(
                    &ctx,
                    &dynamic_report,
                    &request,
                    &version,
                ) {
                    eprintln!("osdk-shim: {error}");
                    return 1;
                }
            }
            // A known companion may still have a shim after uninstall.
            if let Some(backend) = host_owner.as_ref() {
                backend.clone()
            } else {
                eprintln!("osdk-shim: no backend provides `{tool_name}`");
                return 127;
            }
        }
    };

    if system_enabled {
        match if resolve_only {
            execution::resolve_without_probes(&ctx, backend.as_ref(), &idiomatic_probe_cwd)
        } else {
            execution::resolve(&ctx, backend.as_ref(), &idiomatic_probe_cwd)
        } {
            Ok(selection) => {
                if let Some(osdk_core::execution::ExecutionTarget::System(target)) =
                    selection.target
                {
                    // A system Node can supply the runtime for an npm-installed
                    // companion even when it does not publish that launcher.
                    if let Some(command) = *npm_runtime_global {
                        if !target.command_names().contains(&tool_name.as_str()) {
                            return exec_global_command(
                                &ctx,
                                &registry,
                                &tools,
                                command,
                                &forward_args,
                                resolve_only,
                            );
                        }
                    }
                    return exec_system_target(
                        &ctx,
                        &registry,
                        &idiomatic_probe_cwd,
                        target,
                        &tool_name,
                        &forward_args,
                        resolve_only,
                    );
                }
            }
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                return 1;
            }
        }
    }
    // Resolve the active version spec for this backend.
    let dynamic_request = osdk_core::shim::dynamic_request_from_config(&ctx, backend.id());
    let active = match osdk_core::shim::resolve_active_installed_config(
        &ctx,
        backend.as_ref(),
        &idiomatic_probe_cwd,
    ) {
        Ok(active) => active,
        Err(error) => {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    };
    let selection = active
        .as_ref()
        .map(|active| (active.spec.clone(), active.is_range))
        .or_else(|| {
            dynamic_request
                .as_ref()
                .map(|request| (request.spec.to_string(), false))
        });
    let (spec, is_range) = match selection {
        Some(active) => active,
        None => {
            if let Some(command) = *npm_runtime_global {
                return exec_global_command(
                    &ctx,
                    &registry,
                    &tools,
                    command,
                    &forward_args,
                    resolve_only,
                );
            }
            if host_owner
                .as_ref()
                .is_some_and(|owner| owner.id() == backend.id())
            {
                return exec_unselected_host(
                    &ctx,
                    backend.id(),
                    &tool_name,
                    native_args,
                    resolve_only,
                );
            }
            eprintln!(
                "osdk-shim: no version of `{}` selected (set one with `osdk use {}@<version>`)",
                backend.id(),
                backend.id()
            );
            explain_bundled_npm_selection(&tool_name);
            return 1;
        }
    };

    // Resolve spec -> concrete installed version (offline: pick from installed).
    let expanded_spec = match &active {
        Some(active) => active.expand_alias(&ctx.config, &spec),
        None => ctx.config.expand_alias(backend.id(), &spec),
    };
    let expanded_spec = match expanded_spec {
        Ok(spec) => spec,
        Err(e) => {
            eprintln!("osdk-shim: {e}");
            return 1;
        }
    };
    let parsed_dynamic_spec = dynamic_request
        .as_ref()
        .map(|_| VersionSpec::parse(&expanded_spec));
    let version = match parsed_dynamic_spec {
        Some(VersionSpec::Exact(version)) => Some(version),
        _ => resolve_installed(&ctx, backend.as_ref(), &expanded_spec, is_range),
    };
    let version = match version {
        Some(v) => v,
        None => {
            eprintln!(
                "osdk-shim: `{}@{}` is not installed (run `osdk install {}@{}`)",
                backend.id(),
                spec,
                backend.id(),
                spec
            );
            return 1;
        }
    };

    let mut tv = ToolVersion::new(backend.id(), &version);
    let dynamic_install = if let Some(request) = dynamic_request.as_ref() {
        tv.options = request.options.clone();
        match osdk_core::shim::validated_dynamic_install(&ctx, &dynamic_report, request, &version) {
            Ok(install) => Some(install),
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                return 1;
            }
        }
    } else {
        None
    };
    let bin_dirs = dynamic_install
        .as_ref()
        .map(osdk_core::shim::ValidatedDynamicInstall::bin_paths)
        .unwrap_or_else(|| managed_bin_paths(&ctx, backend.as_ref(), &tv));

    let (executable_name, alias_subcommand) = routed_launcher(&tool_name, backend.id());
    let exe = dynamic_install
        .as_ref()
        .and_then(|install| install.executable(executable_name))
        .or_else(|| {
            dynamic_install
                .is_none()
                .then(|| find_exe(&bin_dirs, executable_name))
                .flatten()
        });
    let exe = match exe {
        Some(p) => p,
        None => {
            // Corepack is optional in an installed Node. A global Corepack
            // can use that same Node when the installation has no launcher.
            if backend.id() == "node" && tool_name == "corepack" {
                if let Some(command) = *npm_runtime_global {
                    return exec_global_command(
                        &ctx,
                        &registry,
                        &tools,
                        command,
                        &forward_args,
                        resolve_only,
                    );
                }
            }
            eprintln!(
                "osdk-shim: `{executable_name}` not found in {}@{}",
                backend.id(),
                version
            );
            return 127;
        }
    };
    if refuse_dispatcher_target(&ctx, &tool_name, &exe) {
        return 126;
    }

    let mut exec_env = match backend.exec_env(&ctx, &tv) {
        Ok(env) => env,
        Err(e) => {
            eprintln!("osdk-shim: {e}");
            return 1;
        }
    };
    // The shim directory is deliberately left on PATH.
    //
    // This tool's real bin directories are prepended below. A subprocess may
    // deliberately re-enter the shim to select its own project's version;
    // dispatcher identity is checked on the resolved target instead of using
    // an inherited tool-name marker. Stripping the shim directory was harmful:
    // a build orchestrator is itself a shim, so removing it hid other managed
    // tools too. Under `make` no recipe could see `go`, `node` or `gofmt`, and
    // no PATH the user set could bring them back, because the entry was dropped
    // after their PATH had already been assembled.
    // JVM tools that bundle no runtime abort unless a JDK is visible. A
    // JAVA_HOME the user set themselves is a deliberate choice and is left
    // alone; one this tool's own activation exported describes whichever
    // directory the last prompt saw, so it is recomputed here rather than
    // allowed to outlive that directory. Injected before the tool's own bins so
    // those stay in front.
    let mut jdk_bins = Vec::new();
    if osdk_core::shim::requires_external_jdk(backend.id())
        && !exec_env.contains_key("JAVA_HOME")
        && !osdk_core::shim::process_java_home_is_user_owned()
    {
        match if resolve_only {
            execution::jdk_environment_without_probes(&ctx, &registry, &idiomatic_probe_cwd)
        } else {
            execution::jdk_environment(&ctx, &registry, &idiomatic_probe_cwd)
        } {
            Ok(Some((jdk_paths, jdk_env))) => {
                exec_env.extend(jdk_env);
                if resolve_only {
                    jdk_bins = jdk_paths;
                } else {
                    prepend_env_path(&mut exec_env, jdk_paths);
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                return 1;
            }
        }
    }
    let mut runtime_bins = Vec::new();
    let mut use_system_path = false;
    let mut pnpm_global_bin = None;
    let child_bins = if backend.id().starts_with("npm:") {
        let node_backend = registry.get("node").unwrap();
        let node_bin_paths = match manifest_bound_node_bin_paths(
            &ctx,
            backend.id(),
            dynamic_install
                .as_ref()
                .expect("configured npm backend has validated inventory"),
            &*node_backend,
        ) {
            Ok(paths) => paths,
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                return 1;
            }
        };
        runtime_bins = node_bin_paths;
        let mut paths = runtime_bins.clone();
        paths.extend(bin_dirs);
        paths
    } else if osdk_core::execution::enabled(&ctx) && matches!(backend.id(), "npm" | "pnpm" | "yarn")
    {
        let select_runtime = if resolve_only {
            execution::runtime_environment_without_probes
        } else {
            execution::runtime_environment
        };
        let (mut node_bins, node_env) =
            match select_runtime(&ctx, &registry, &idiomatic_probe_cwd, "node") {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!("osdk-shim: {error}");
                    return 1;
                }
            };
        exec_env.extend(node_env);
        runtime_bins = node_bins.clone();
        node_bins.extend(bin_dirs);
        use_system_path = true;
        node_bins
    } else if backend.id() == "pnpm" || backend.id() == "yarn" {
        let node_backend = registry.get("node").unwrap();
        let active_node = match resolve_active_config(
            "node",
            &idiomatic_probe_cwd,
            &ctx.config,
            &[".nvmrc", ".node-version"],
        ) {
            Ok(active) => active,
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                return 1;
            }
        };
        let node_version = active_node
            .as_ref()
            .and_then(|active| {
                resolve_installed(&ctx, &*node_backend, &active.spec, active.is_range)
            })
            .or_else(|| node_backend.list_installed(&ctx).ok()?.into_iter().last());
        let Some(node_version) = node_version else {
            eprintln!(
                "osdk-shim: {}",
                osdk_core::t!("err.shim_managed_node_required", tool = backend.id())
            );
            return 1;
        };
        let node = ToolVersion::new("node", node_version);
        runtime_bins = managed_bin_paths(&ctx, &*node_backend, &node);
        let mut paths = bin_dirs;
        paths.extend(runtime_bins.clone());
        if backend.id() == "pnpm" {
            // pnpm 11 self-checks that its global bin dir ($PNPM_HOME/bin) is on
            // PATH before a global install. Put it there so a redirected
            // `pnpm add -g` is accepted; the user's shell still resolves these
            // commands through the shims dir, which activation keeps ahead.
            pnpm_global_bin = Some(ctx.dirs.pnpm_global_home().join("bin"));
        }
        paths
    } else {
        if backend.id() == "node" {
            runtime_bins = bin_dirs.clone();
        }
        bin_dirs
    };
    if resolve_only {
        let root = dynamic_install
            .as_ref()
            .map(|install| install.install_root().to_path_buf())
            .unwrap_or_else(|| ctx.dirs.install_path(backend.id(), &version));
        let mut roots = vec![root];
        if backend.id() == "rust" {
            if let Some(linked) = osdk_core::backend::rust::RustBackend::linked_path(&ctx, &version)
            {
                roots.push(linked);
            }
        }
        let mut plan = execution::node_child_path_plan(&ctx, child_bins, &runtime_bins);
        if let Some(bin) = pnpm_global_bin {
            plan.paths.insert(0, bin);
            plan.insert_at += 1;
        }
        plan.paths.extend(jdk_bins);
        return resolution::emit(
            &ctx,
            &tool_name,
            backend.id(),
            "managed",
            Some(&version),
            &exe,
            alias_subcommand.into_iter().map(OsString::from).collect(),
            plan.paths,
            roots,
            Some((plan.insert_at, plan.launchers)),
            &exec_env,
            system_enabled,
        );
    }
    let child_bins = match osdk_core::execution::node_child_path(&ctx, child_bins, &runtime_bins) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    };
    if use_system_path {
        match osdk_core::execution::path_with(&ctx, child_bins) {
            Ok(path) => {
                exec_env.insert("PATH".into(), path);
            }
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                return 1;
            }
        }
    } else {
        prepend_env_path(
            &mut exec_env,
            pnpm_global_bin.into_iter().chain(child_bins).collect(),
        );
    }

    if package_manager_for_backend(backend.id(), &tool_name, &version).is_some()
        || tool_name == "uv"
        || tool_name == "go"
    {
        if let Err(error) = apply_package_sources(
            &ctx,
            &cwd,
            &tool_name,
            Some(&version),
            &forward_args,
            &mut exec_env,
        ) {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    }

    let global_owner = global_owner_for_tool(&tool_name);
    let routed_args;
    let exec_args = if let Some(subcommand) = alias_subcommand {
        routed_args = std::iter::once(subcommand.to_string())
            .chain(forward_args.iter().cloned())
            .collect::<Vec<_>>();
        routed_args.as_slice()
    } else {
        forward_args.as_slice()
    };
    match global_owner {
        // Package managers that persist global bins: run to completion, then
        // sync their redirected global bin shims so no manual reshim is needed.
        Some(owner) => run_and_sync_global(
            &ctx,
            &registry,
            &dynamic_report,
            &cwd,
            owner,
            &exe,
            exec_args,
            &exec_env,
        ),
        None => exec(&exe, exec_args, &exec_env),
    }
}

fn exec_unselected_host(
    ctx: &Ctx,
    tool: &str,
    name: &str,
    args: &[OsString],
    resolve_only: bool,
) -> i32 {
    let reason = if std::env::var_os(execution::SHIM_HOST_FALLBACK_ENV).as_deref()
        == Some(OsStr::new("0"))
    {
        "host PATH fallback is disabled by OSDK_SHIM_HOST_FALLBACK=0".to_string()
    } else {
        match if resolve_only {
            execution::shim_host_command_without_probes(ctx, tool, name)
        } else {
            execution::shim_host_command(ctx, tool, name)
        } {
            Ok(Some(target)) => {
                if resolve_only {
                    let bins = target.bin_dirs;
                    return resolution::emit(
                        ctx,
                        name,
                        tool,
                        "host",
                        None,
                        &target.executable,
                        target
                            .script
                            .into_iter()
                            .map(PathBuf::into_os_string)
                            .collect(),
                        bins,
                        vec![],
                        None,
                        &Default::default(),
                        true,
                    );
                }
                let args = target
                    .script
                    .into_iter()
                    .map(|path| path.into_os_string())
                    .chain(args.iter().cloned())
                    .collect::<Vec<_>>();
                return exec_environment(&target.executable, &args, &target.env, true);
            }
            Ok(None) => "no eligible host executable on the original PATH".to_string(),
            Err(error) => format!("host PATH executable could not be used: {error}"),
        }
    };
    eprintln!(
        "osdk-shim: no version of `{tool}` selected for `{name}`: {reason}. \
         Run `osdk use {tool}@<version>` to install and select a version, or invoke your host `{name}` by absolute path."
    );
    explain_bundled_npm_selection(name);
    1
}

fn explain_bundled_npm_selection(name: &str) {
    if matches!(name, "npm" | "npx") {
        eprintln!("For bundled npm, select an installed Node with `osdk use node@<version>` in a project or `osdk use --global node@<version>` as the outside-project default. Inspect `osdk current node --sources`. Installing Node alone does not select a default.");
    }
}

fn apply_package_sources(
    ctx: &Ctx,
    cwd: &Path,
    name: &str,
    version: Option<&str>,
    args: &[String],
    env: &mut std::collections::BTreeMap<String, String>,
) -> osdk_core::error::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(osdk_core::package_sources::apply(
        ctx, cwd, name, version, args, env,
    ))?;
    Ok(())
}

fn exec_system_target(
    ctx: &osdk_core::backend::Ctx,
    registry: &osdk_core::backend::registry::Registry,
    cwd: &std::path::Path,
    mut target: osdk_core::execution::SystemTarget,
    name: &str,
    args: &[String],
    resolve_only: bool,
) -> i32 {
    if resolve_only {
        let result = (|| -> osdk_core::error::Result<_> {
            let (executable_name, subcommand) = routed_launcher(name, &target.tool);
            let executable = target.command(ctx, executable_name)?;
            let (mut bins, mut env) = if matches!(target.tool.as_str(), "npm" | "pnpm" | "yarn")
                || matches!(name, "npm" | "npx")
            {
                execution::runtime_environment_without_probes(ctx, registry, cwd, "node")?
            } else {
                (Vec::new(), Default::default())
            };
            let runtime_bins = bins.clone();
            bins.push(target.bin_dir().to_path_buf());
            let plan = execution::node_child_path_plan(ctx, bins, &runtime_bins);
            env.extend(target.env.clone());
            Ok((executable, subcommand, plan, env))
        })();
        return match result {
            Ok((executable, subcommand, plan, env)) => resolution::emit(
                ctx,
                name,
                &target.tool,
                "system",
                target.version.as_deref(),
                &executable,
                subcommand.into_iter().map(OsString::from).collect(),
                plan.paths,
                vec![],
                Some((plan.insert_at, plan.launchers)),
                &env,
                true,
            ),
            Err(error) => {
                eprintln!("osdk-shim: {error}");
                1
            }
        };
    }
    let prepare = || -> osdk_core::error::Result<_> {
        if matches!(target.tool.as_str(), "npm" | "pnpm" | "yarn") || matches!(name, "npm" | "npx")
        {
            return execution::system_package_manager_env(
                ctx,
                registry,
                cwd,
                &target,
                execution::ManagerPurpose::Execute,
            );
        }
        let bins = [target.bin_dir().to_path_buf()];
        let mut env = std::collections::BTreeMap::new();
        env.insert("PATH".into(), osdk_core::execution::path_with(ctx, bins)?);
        Ok(env)
    };
    let mut env = match prepare() {
        Ok(env) => env,
        Err(error) => {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    };
    if let Err(error) = target.verify(ctx, &env) {
        eprintln!("osdk-shim: {error}");
        return 1;
    }
    let (executable_name, subcommand) = routed_launcher(name, &target.tool);
    let executable = match target.command(ctx, executable_name) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    };
    if let Err(error) =
        apply_package_sources(ctx, cwd, name, target.version.as_deref(), args, &mut env)
    {
        eprintln!("osdk-shim: {error}");
        return 1;
    }
    let args: Vec<_> = subcommand
        .into_iter()
        .map(str::to_string)
        .chain(args.iter().cloned())
        .collect();
    if matches!(name, "npm" | "pnpm") {
        let native_env = target.environment(&env);
        let child_env: std::collections::BTreeMap<String, String> = native_env
            .iter()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let invocation =
            osdk_core::global_scripts::GlobalInvocation::from_manager_args(name, &args, &child_env)
                .expect("supported global manager");
        if matches!(
            invocation.kind,
            osdk_core::global_scripts::GlobalInvocationKind::Other
        ) {
            return exec_environment(&executable, &args, &native_env, true);
        }
        let context = osdk_core::global_scripts::GlobalDiagnosticContext::native(
            name,
            &executable,
            &args,
            child_env.clone(),
            cwd,
        );
        let sources = context
            .as_ref()
            .ok()
            .and_then(osdk_core::global_scripts::sources::SourceCapture::begin);
        let code = run_child_status_with_env(&executable, &args, &native_env);
        if let Some(sources) = sources {
            sources.finish(code);
        }
        match context {
            Ok(context) => {
                if let Some(report) = diagnose_global_scripts(&ctx.dirs, &context) {
                    for diagnostic in &report.packages {
                        for line in osdk_core::global_scripts::render_diagnostic(diagnostic) {
                            eprintln!("osdk: {line}");
                        }
                    }
                }
            }
            Err(error) => eprintln!(
                "osdk: {}",
                osdk_core::t!("doctor.global_scripts_unknown", detail = error)
            ),
        }
        return code;
    }
    let mut command = Command::new(&executable);
    command
        .args(args)
        .env_clear()
        .envs(target.environment(&env))
        .env_remove("OSDK_SHIM_ACTIVE");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        eprintln!("osdk-shim: system execution failed: {error}");
        126
    }
    #[cfg(not(unix))]
    {
        match command.status() {
            Ok(status) => status.code().unwrap_or(1),
            Err(error) => {
                eprintln!("osdk-shim: system execution failed: {error}");
                126
            }
        }
    }
}

fn manifest_bound_node_bin_paths(
    ctx: &osdk_core::backend::Ctx,
    npm_backend: &str,
    install: &osdk_core::shim::ValidatedDynamicInstall,
    node_backend: &dyn osdk_core::backend::Backend,
) -> Result<Vec<PathBuf>, String> {
    let required = || osdk_core::t!("err.shim_managed_node_required", tool = npm_backend);
    let recorded = install
        .identity()
        .dependencies
        .iter()
        .find(|dependency| {
            dependency.kind == osdk_core::tool::InstallDependencyKind::Runtime
                && dependency.id == "node"
        })
        .map(|dependency| dependency.version.as_str())
        .ok_or_else(&required)?;
    let node_version = match VersionSpec::parse(recorded) {
        // The manifest records the concrete runtime identity selected during
        // installation. Reject aliases, ranges, prefixes, and even textual
        // normalization so execution cannot drift to another installed Node.
        VersionSpec::Exact(version) if version == recorded => version,
        _ => return Err(required()),
    };
    let installed = node_backend.list_installed(ctx).map_err(|_| required())?;
    if !installed.iter().any(|version| version == &node_version) {
        return Err(required());
    }
    let node = ToolVersion::new("node", node_version);
    let bin_paths = managed_bin_paths(ctx, node_backend, &node);
    if find_exe(&bin_paths, "node").is_none() {
        return Err(required());
    }
    Ok(bin_paths)
}

fn routed_launcher<'a>(tool_name: &'a str, backend: &str) -> (&'a str, Option<&'static str>) {
    match (backend, tool_name) {
        ("pnpm", "pnpx") => ("pnpm", Some("dlx")),
        ("bun", "bunx") => ("bun", Some("x")),
        _ => (tool_name, None),
    }
}

/// Refuse to dispatch a tool when the project config carries an unreviewed key
/// that would change *this* dispatch.
///
/// Only those keys. The shim runs on every command invocation, so anything it
/// refuses becomes unusable in that directory -- and a refusal the shim cannot
/// act on is pure cost. Adding a `[sys.pkg]` block used to make `cargo --version`
/// fail here with "project config is not trusted", a message about installing
/// system packages produced by a command that installs nothing; trust is bound
/// to the file hash, so every later edit re-locked every tool again.
///
/// `osdk install`, `osdk pkg` and `osdk run` still evaluate the full set before
/// they act, which is where those keys actually take effect.
fn ensure_project_config_trusted(dirs: &Dirs, cwd: &std::path::Path) -> Result<(), String> {
    let Some(project_config) = osdk_core::trust::project_config(cwd).map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let rel_base = osdk_core::project::discover(cwd, &dirs.config)
        .ok()
        .flatten()
        .filter(|ctx| ctx.is_external())
        .map(|ctx| ctx.root);
    for project_config in
        osdk_core::config::inheritance::sources(&project_config, rel_base.as_deref())
            .map_err(|e| e.to_string())?
    {
        let requirements: Vec<_> =
            osdk_core::trust::trust_requirements(&project_config, &osdk_core::trust::Scope::ALL)
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(osdk_core::trust::affects_tool_dispatch)
                .collect();
        if requirements.is_empty() {
            continue;
        }
        let trusted_paths = std::env::var_os("OSDK_TRUSTED_CONFIG_PATHS");
        if !osdk_core::trust::is_trusted(&dirs.config, &project_config, trusted_paths.as_ref())
            .map_err(|e| e.to_string())?
        {
            return Err(osdk_core::t!(
                "err.untrusted_config",
                path = dunce::simplified(&project_config).display(),
                requirements = osdk_core::trust::describe_requirements(&requirements)
            ));
        }
    }
    Ok(())
}

fn package_manager_for_backend(
    backend: &str,
    executable_alias: &str,
    backend_version: &str,
) -> Option<PackageManager> {
    let belongs_to_manager = match backend {
        // Package-manager launchers may come from their independent backend
        // or from Node/Corepack. Registry behavior follows the command name.
        "node" => osdk_core::shim::package_manager_backend_for_command(executable_alias).is_some(),
        "npm" => matches!(executable_alias, "npm" | "npx"),
        "pnpm" => matches!(executable_alias, "pnpm" | "pnpx"),
        "yarn" => matches!(executable_alias, "yarn" | "yarnpkg"),
        "bun" => matches!(executable_alias, "bun" | "bunx"),
        "deno" => executable_alias == "deno",
        _ => false,
    };
    let version = if backend == "node" && matches!(executable_alias, "yarn" | "yarnpkg") {
        None
    } else {
        Some(backend_version)
    };
    belongs_to_manager
        .then(|| manager_for_command(executable_alias, version))
        .flatten()
}

fn prepend_env_path(env: &mut std::collections::BTreeMap<String, String>, paths: Vec<PathBuf>) {
    let existing = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let mut combined = paths;
    combined.extend(std::env::split_paths(&existing));
    if let Ok(value) = std::env::join_paths(combined) {
        env.insert("PATH".into(), value.to_string_lossy().into_owned());
    }
}

/// Determine the tool name and args to forward.
/// Was the binary run as `osdk-shim ...` rather than through a shim name?
///
/// Shares `parse_invocation`'s rule so the two cannot drift: only the direct
/// form may carry shim flags, because under a tool name `--version` belongs to
/// that tool and must be forwarded untouched.
fn is_direct_invocation(args: &[OsString]) -> bool {
    let argv0 = args.first().map(OsString::as_os_str).unwrap_or_default();
    basename_no_ext(argv0) == "osdk-shim"
}

fn parse_invocation(args: &[OsString]) -> (Option<String>, &[OsString]) {
    let argv0 = args.first().map(OsString::as_os_str).unwrap_or_default();
    let base = basename_no_ext(argv0);
    if base == "osdk-shim" {
        // Direct form: osdk-shim <tool> <args...>
        let tool = args.get(1).map(|s| basename_no_ext(s));
        let rest = if args.len() > 2 { &args[2..] } else { &[] };
        (tool, rest)
    } else if base.is_empty() {
        (None, &[])
    } else {
        (Some(base), &args[1..])
    }
}

fn basename_no_ext(p: &OsStr) -> String {
    let name = Path::new(p)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    #[cfg(windows)]
    {
        for ext in [".exe", ".cmd", ".bat"] {
            if name.to_ascii_lowercase().ends_with(ext) {
                return name[..name.len() - ext.len()].to_string();
            }
        }
    }
    name
}

/// Resolve direct, package-manager, and dynamic routes before looking for a
/// companion command in ordinary installations.
fn owning_backend(
    registry: &Registry,
    ctx: &Ctx,
    cwd: &Path,
    tool_name: &str,
    dynamic_report: &ScanReport,
    installed_owner: impl FnOnce() -> Option<Arc<dyn Backend>>,
) -> Option<Arc<dyn Backend>> {
    if let Some(manager_id) = osdk_core::shim::package_manager_backend_for_command(tool_name) {
        let manager = registry.get(manager_id).ok()?;
        // The doctor evaluates the same route, so a standalone manager that is
        // installed but not selected cannot be mistaken for the one the shim
        // runs.
        return match osdk_core::shim::package_manager_route(registry, ctx, cwd, tool_name)? {
            osdk_core::shim::PackageManagerRoute::NodeBundled => registry.get("node").ok(),
            osdk_core::shim::PackageManagerRoute::Independent
            | osdk_core::shim::PackageManagerRoute::Unselected => Some(manager),
        };
    }
    registry
        .get(tool_name)
        .ok()
        .or_else(|| dynamic_backend_for_bin(registry, ctx, dynamic_report, tool_name))
        .or_else(installed_owner)
}

struct ShimClaim {
    backend: Arc<dyn Backend>,
    installed: bool,
}

fn installed_shim_owner(name: &str, claimants: &[ShimClaim]) -> Option<Arc<dyn Backend>> {
    select_shim_owner(
        name,
        claimants
            .iter()
            .filter(|claim| claim.installed)
            .map(|claim| &claim.backend),
    )
    .map(|(backend, _)| backend)
}

fn shim_claimants(
    registry: &Registry,
    ctx: &Ctx,
    cwd: &Path,
    name: &str,
    system_enabled: bool,
) -> Vec<ShimClaim> {
    registry
        .all()
        .iter()
        .filter(|backend| {
            osdk_core::shim::shim_is_enabled(&ctx.config.settings.shims, backend.id(), name)
        })
        .filter_map(|backend| {
            let external = system_enabled
                && matches!(
                    execution::resolve_without_probes(ctx, backend.as_ref(), cwd)
                        .ok()
                        .and_then(|selection| selection.target),
                    Some(execution::ExecutionTarget::System(target))
                        if target.published_names(ctx).iter().any(|bin| bin == name)
                );
            let installed = external
                || backend.list_installed(ctx).is_ok_and(|versions| {
                    versions.into_iter().any(|version| {
                        backend
                            .bin_names(ctx, &ToolVersion::new(backend.id(), version))
                            .is_ok_and(|bins| bins.iter().any(|bin| bin == name))
                    })
                });
            (installed
                || (!system_enabled && backend.declared_bin_names().iter().any(|bin| bin == name)))
            .then(|| ShimClaim {
                backend: backend.clone(),
                installed,
            })
        })
        .collect()
}

/// On a conflict, return the first claimant for legacy managed routing. Host
/// fallback requires a sole claimant or an existing publication precedence rule.
fn select_shim_owner<'a>(
    name: &str,
    claimants: impl Iterator<Item = &'a Arc<dyn Backend>>,
) -> Option<(Arc<dyn Backend>, bool)> {
    let claimants: Vec<_> = claimants.collect();
    let first = *claimants.first()?;
    if claimants.len() == 1 {
        return Some((first.clone(), true));
    }
    let ids = claimants
        .iter()
        .map(|backend| backend.id().to_owned())
        .collect();
    let winner = osdk_core::shim::precedence_winner(name, &ids)
        .and_then(|winner| claimants.iter().find(|backend| backend.id() == winner))
        .copied();
    Some((winner.unwrap_or(first).clone(), winner.is_some()))
}

fn dynamic_backend_for_bin(
    registry: &Registry,
    ctx: &osdk_core::backend::Ctx,
    report: &ScanReport,
    tool_name: &str,
) -> Option<std::sync::Arc<dyn osdk_core::backend::Backend>> {
    // Honour the shim settings here too: a command the user exposed has a shim on
    // disk, so this lookup must be able to route it, or the shim would exist and
    // then fail to find its own backend (docs/bugs/008).
    let owners =
        osdk_core::shim::dynamic_bin_ownership_with_settings(report, &ctx.config.settings.shims);
    let candidates = owners.get(tool_name)?;
    let owner_ids = candidates
        .iter()
        .map(|candidate| candidate.canonical_id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let configured = osdk_core::shim::configured_dynamic_ids(ctx, report);
    let matching_configured = owner_ids
        .iter()
        .filter(|owner_id| {
            configured
                .iter()
                .any(|configured_id| configured_id == *owner_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    if matching_configured.len() == 1 {
        return registry.get(&matching_configured[0]).ok();
    }
    if owner_ids.len() == 1 {
        // The sole installed candidate is not selected, so it cannot run: the
        // launcher would only fail with "no version selected". Do not claim the
        // name then, so another source (such as a same-named `npm i -g` command)
        // can handle it through the caller's global-command fallback.
        return None;
    }
    let conflicting = if matching_configured.is_empty() {
        owner_ids.into_iter().collect::<Vec<_>>()
    } else {
        matching_configured
    };
    let owners = conflicting.join(", ");
    if !owners.is_empty() {
        eprintln!(
            "osdk-shim: {}",
            osdk_core::t!(
                "err.shim_dynamic_route_conflict",
                tool = tool_name,
                owners = owners
            )
        );
    }
    None
}

fn configured_dynamic_request_for_bin(
    registry: &Registry,
    ctx: &osdk_core::backend::Ctx,
    tool_name: &str,
    report: &ScanReport,
) -> Option<(osdk_core::version::ToolRequest, String)> {
    for backend_id in osdk_core::shim::configured_dynamic_ids(ctx, report) {
        let Some(request) = osdk_core::shim::dynamic_request_from_config(ctx, &backend_id) else {
            continue;
        };
        let VersionSpec::Exact(version) = request.spec.clone() else {
            continue;
        };
        if registry.get(&backend_id).is_err() {
            continue;
        }
        if directly_configured_dynamic_bin(ctx, &backend_id, tool_name) {
            return Some((request, version));
        }
    }
    None
}

fn directly_configured_dynamic_bin(
    ctx: &osdk_core::backend::Ctx,
    backend_id: &str,
    name: &str,
) -> bool {
    ctx.config.tools.iter().any(|(key, value)| {
        let direct_id = osdk_core::inventory::canonical_dynamic_id(key).ok();
        let targets_backend = direct_id.as_deref() == Some(backend_id)
            || osdk_core::version::ToolRequest::parse(value)
                .is_ok_and(|candidate| candidate.backend == backend_id);
        targets_backend
            && (key.strip_prefix("tool.") == Some(name)
                || direct_id
                    .as_deref()
                    .is_some_and(|id| dynamic_default_bin(id) == Some(name)))
    })
}

fn has_dynamic_shim_owner(ctx: &osdk_core::backend::Ctx, report: &ScanReport, name: &str) -> bool {
    osdk_core::shim::dynamic_bin_ownership_with_settings(report, &ctx.config.settings.shims)
        .contains_key(name)
        || osdk_core::shim::configured_dynamic_ids(ctx, report)
            .iter()
            .any(|id| directly_configured_dynamic_bin(ctx, id, name))
}

fn dynamic_default_bin(backend_id: &str) -> Option<&str> {
    backend_id.split_once(':')?.1.rsplit('/').next()
}

fn make_ctx(dirs: Dirs, platform: Platform, config: Config) -> osdk_core::backend::Ctx {
    use std::sync::Arc;
    // A minimal client is required by Ctx; the shim never uses it for network.
    let client = osdk_core::http::client().unwrap_or_default();
    let cas = Arc::new(osdk_core::store::Cas::new(dirs.store.clone()));
    osdk_core::backend::Ctx {
        dirs,
        platform,
        config,
        client,
        cas,
        show_progress: false,
    }
}

/// Resolve a spec against locally installed versions (no network).
///
/// `java = "17.0.10"` is an exact semver whose install is named `17.0.10+7`;
/// the shared matcher falls back to the selector, which ignores build
/// metadata, as activation does.
fn resolve_installed(
    ctx: &osdk_core::backend::Ctx,
    backend: &dyn osdk_core::backend::Backend,
    spec: &str,
    is_range: bool,
) -> Option<String> {
    let installed = backend.list_installed(ctx).ok()?;
    osdk_core::version::installed_match(ctx, backend.id(), spec, is_range, &installed)
}

fn managed_bin_paths(
    ctx: &osdk_core::backend::Ctx,
    backend: &dyn osdk_core::backend::Backend,
    version: &ToolVersion,
) -> Vec<PathBuf> {
    let mut paths = backend.bin_paths(ctx, version).unwrap_or_default();
    paths.sort();
    paths.dedup();
    paths
}

fn find_exe(bin_dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let candidates = exe_candidates(name);
    for dir in bin_dirs {
        for cand in &candidates {
            let p = dir.join(cand);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// A command resolved from a redirected npm/pnpm global bin directory.
struct GlobalCommand {
    name: String,
    owner: std::sync::Arc<dyn osdk_core::backend::Backend>,
    launcher: PathBuf,
    bin_dir: PathBuf,
    preferred_backend: Option<&'static str>,
}

/// Find a package installed directly with `npm i -g` / `pnpm add -g`, by name,
/// scanning the redirected global bin directories.
fn global_command_for_name(
    registry: &Registry,
    ctx: &osdk_core::backend::Ctx,
    cwd: &Path,
    name: &str,
) -> Option<GlobalCommand> {
    for source in osdk_core::shim::global_bin_sources(ctx) {
        // Updating npm (or installing node) in the redirected npm prefix
        // does not claim Node's or the npm backend's runtime shims.
        if source.owner == "npm"
            && (name == "node"
                || osdk_core::shim::package_manager_backend_for_command(name) == Some("npm"))
        {
            continue;
        }
        if !source.names.iter().any(|candidate| candidate == name) {
            continue;
        }
        let Some(launcher) = find_exe(std::slice::from_ref(&source.bin_dir), name) else {
            continue;
        };
        let Ok(owner) = registry.get(source.owner) else {
            continue;
        };
        let preferred_backend = if source.owner == "npm" {
            match osdk_core::shim::package_manager_backend_for_command(name) {
                Some(manager @ ("pnpm" | "yarn")) => Some(manager),
                _ => match name {
                    "corepack" => Some("node"),
                    "bun" | "bunx" => Some("bun"),
                    _ => None,
                },
            }
        } else {
            None
        };
        if preferred_backend.is_some() {
            let node = registry.get("node").ok()?;
            // These npm launchers need a Node selection. Leave the name to
            // the host PATH when there's none, but keep declaration errors
            // and unavailable versions authoritative.
            if execution::resolve_without_probes(ctx, node.as_ref(), cwd)
                .is_ok_and(|selection| selection.target.is_none())
            {
                continue;
            }
        }
        return Some(GlobalCommand {
            name: name.into(),
            owner,
            launcher,
            bin_dir: source.bin_dir,
            preferred_backend,
        });
    }
    None
}

/// Native globals are applications, not installations of their package manager.
/// Supply only their runtime host, using the same selection policy as `exec`.
fn exec_global_command(
    ctx: &osdk_core::backend::Ctx,
    registry: &Registry,
    _tools: &std::collections::BTreeMap<String, String>,
    command: &GlobalCommand,
    forward_args: &[String],
    resolve_only: bool,
) -> i32 {
    if refuse_dispatcher_target(ctx, &command.name, &command.launcher) {
        return 126;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let host = osdk_core::shim::native_global_runtime(&command.launcher, command.owner.id());
    let prepare = || -> osdk_core::error::Result<_> {
        let mut env = std::collections::BTreeMap::new();
        let mut bins = Vec::new();
        let mut runtime_bins = Vec::new();
        let mut external = None;
        if let Some(host) = host {
            let backend = registry.get(host)?;
            match (if resolve_only {
                execution::resolve_without_probes(ctx, backend.as_ref(), &cwd)
            } else {
                execution::resolve(ctx, backend.as_ref(), &cwd)
            })?
            .target
            {
                Some(osdk_core::execution::ExecutionTarget::System(mut target)) => {
                    env.insert(
                        "PATH".into(),
                        osdk_core::execution::path_with(ctx, [target.bin_dir().to_path_buf()])?,
                    );
                    if !resolve_only {
                        target.verify(ctx, &env)?;
                    }
                    bins.push(target.bin_dir().to_path_buf());
                    external = Some(target);
                }
                _ => {
                    let runtime_env;
                    let select_runtime = if resolve_only {
                        execution::runtime_environment_without_probes
                    } else {
                        execution::runtime_environment
                    };
                    (runtime_bins, runtime_env) = select_runtime(ctx, registry, &cwd, host)?;
                    let executable = find_exe(&runtime_bins, host).filter(|path| {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            std::fs::metadata(path)
                                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = path;
                            true
                        }
                    });
                    if executable.is_none() {
                        return Err(osdk_core::error::Error::config(format!(
                            "selected {host} runtime executable is missing or not executable"
                        )));
                    }
                    bins.extend(runtime_bins.clone());
                    env.extend(runtime_env);
                }
            }
        }
        bins.push(command.bin_dir.clone());
        if resolve_only {
            let plan = if host == Some("node") && external.is_none() {
                execution::node_child_path_plan(ctx, bins, &runtime_bins)
            } else {
                execution::NodeChildPathPlan {
                    paths: bins,
                    launchers: Vec::new(),
                    insert_at: 0,
                }
            };
            return Ok((env, external, plan));
        }
        if external.is_some() {
            env.insert("PATH".into(), osdk_core::execution::path_with(ctx, bins)?);
        } else {
            let bins = if host == Some("node") {
                osdk_core::execution::node_child_path(ctx, bins, &runtime_bins)?
            } else {
                bins
            };
            prepend_env_path(&mut env, bins);
        }
        Ok((
            env,
            external,
            execution::NodeChildPathPlan {
                paths: Vec::new(),
                launchers: Vec::new(),
                insert_at: 0,
            },
        ))
    };
    let (mut env, external, plan) = match prepare() {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("osdk-shim: {error}");
            if let Some(host) = host {
                eprintln!("This global package is retained, but needs a selected, installed {host} runtime. Inspect `osdk current {host} --sources`; select one for this project with `osdk use {host}@<version>` or outside projects with `osdk use --global {host}@<version>`. No runtime was installed automatically.");
            }
            return 1;
        }
    };
    if resolve_only {
        let roots = resolution::global_roots(ctx, &command.bin_dir);
        let requires_verification = external.is_some() || execution::enabled(ctx);
        if let Some(target) = &external {
            env.extend(target.env.clone());
        }
        return resolution::emit(
            ctx,
            &command.name,
            command.owner.id(),
            "global",
            None,
            &command.launcher,
            Vec::new(),
            plan.paths,
            roots,
            Some((plan.insert_at, plan.launchers)),
            &env,
            requires_verification,
        );
    }
    if matches!(command.preferred_backend, Some("pnpm" | "yarn" | "bun")) {
        // A shared Yarn launcher has its own version, independent of Node.
        // Unknown versions keep the user's native settings.
        let version = (command.preferred_backend == Some("yarn"))
            .then(|| osdk_core::global_scripts::shared_yarn_version(&command.launcher))
            .flatten();
        if let Err(error) = apply_package_sources(
            ctx,
            &cwd,
            &command.name,
            version.as_deref(),
            forward_args,
            &mut env,
        ) {
            eprintln!("osdk-shim: {error}");
            return 1;
        }
    }
    if let Some(target) = external {
        exec_environment(
            &command.launcher,
            forward_args,
            &target.environment(&env),
            true,
        )
    } else {
        exec(&command.launcher, forward_args, &env)
    }
}

#[cfg(windows)]
fn exe_candidates(name: &str) -> Vec<String> {
    vec![
        format!("{name}.exe"),
        format!("{name}.cmd"),
        format!("{name}.bat"),
        name.to_string(),
    ]
}

#[cfg(not(windows))]
fn exe_candidates(name: &str) -> Vec<String> {
    vec![name.to_string()]
}

fn exec(exe: &PathBuf, args: &[String], env: &std::collections::BTreeMap<String, String>) -> i32 {
    let env = env.iter().map(|(k, v)| (k.into(), v.into())).collect();
    exec_environment(exe, args, &env, false)
}

fn refuse_dispatcher_target(
    ctx: &osdk_core::backend::Ctx,
    name: &str,
    exe: &std::path::Path,
) -> bool {
    if !osdk_core::execution::is_osdk_dispatcher(ctx, exe) {
        return false;
    }
    eprintln!(
        "osdk-shim: recursive shim target for `{name}`: {}",
        exe.display()
    );
    true
}

#[cfg(unix)]
fn exec_environment(
    exe: &PathBuf,
    args: &[impl AsRef<std::ffi::OsStr>],
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    clear: bool,
) -> i32 {
    use std::os::unix::process::CommandExt;
    // Replace the current process so signals/exit codes pass through cleanly.
    let mut command = Command::new(exe);
    if clear {
        command.env_clear();
    }
    let err = command
        .args(args)
        .envs(env)
        .env_remove("OSDK_SHIM_ACTIVE")
        .exec();
    eprintln!("osdk-shim: failed to exec {}: {err}", exe.display());
    126
}

#[cfg(not(unix))]
fn exec_environment(
    exe: &PathBuf,
    args: &[impl AsRef<std::ffi::OsStr>],
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    clear: bool,
) -> i32 {
    let extension = exe
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let mut command =
        if extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat") {
            let mut command = Command::new(
                std::env::var_os("ComSpec").unwrap_or_else(|| std::ffi::OsString::from("cmd.exe")),
            );
            let command_path = match windows_command_path(exe) {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("osdk-shim: failed to prepare {}: {error}", exe.display());
                    return 126;
                }
            };
            command.args(["/D", "/S", "/C", "call"]).arg(command_path);
            command
        } else {
            Command::new(exe)
        };
    if clear {
        command.env_clear();
    }
    match command
        .args(args)
        .envs(env)
        .env_remove("OSDK_SHIM_ACTIVE")
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("osdk-shim: failed to run {}: {e}", exe.display());
            126
        }
    }
}

/// Map the invoked command to the package-manager owner whose redirected global
/// bin dir should be reconciled after the process exits. Only package managers
/// that persist global bins are listed; npx/bunx/dlx run ephemerally.
fn global_owner_for_tool(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "npm" => Some("npm"),
        "pnpm" => Some("pnpm"),
        "yarn" | "yarnpkg" => Some("yarn"),
        "bun" => Some("bun"),
        "deno" => Some("deno"),
        _ => None,
    }
}

/// Run a package manager to completion, then reconcile its redirected global
/// bin shims so a global install/uninstall takes effect without a manual reshim.
/// Returns the child's exit code.
#[allow(clippy::too_many_arguments)]
fn run_and_sync_global(
    ctx: &osdk_core::backend::Ctx,
    registry: &Registry,
    dynamic_report: &ScanReport,
    cwd: &std::path::Path,
    owner: &str,
    exe: &PathBuf,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> i32 {
    let child_env = global_child_environment(env);
    let context = global_script_context(&ctx.dirs, cwd, owner, exe, args, &child_env);
    let sources = context
        .as_ref()
        .and_then(osdk_core::global_scripts::sources::SourceCapture::begin);
    #[cfg(unix)]
    let code = run_child_status(exe, args, env);
    #[cfg(not(unix))]
    // The Windows exec already spawns and waits (there is no process replacement).
    let code = exec(exe, args, env);
    if let Some(sources) = sources {
        sources.finish(code);
    }
    reconcile_after_run(ctx, registry, dynamic_report, cwd, owner);
    if let Some(report) = context
        .as_ref()
        .and_then(|context| diagnose_global_scripts(&ctx.dirs, context))
    {
        for diagnostic in &report.packages {
            for line in osdk_core::global_scripts::render_diagnostic(diagnostic) {
                eprintln!("osdk: {line}");
            }
        }
        for unknown in &report.unknowns {
            eprintln!("osdk: global package diagnosis skipped {unknown}");
        }
    }
    code
}

/// After a global npm/pnpm install, update or remove, inspect the packages that
/// are now present and print actionable hints for blocked install scripts or
/// suspicious bin artifacts.
///
/// This never changes the child's exit code, never edits a config file, and
/// never runs package code. Version queries (`npm --version`) and other
/// non-installing commands are classified as `Other` and do no package scan.
fn global_child_environment(
    overrides: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    // The child inherits the shim's environment and then applies the exact
    // overrides osdk passed to the manager. Diagnostics must see the same view.
    let mut child_env: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    child_env.extend(
        overrides
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    child_env
}

fn global_script_context(
    dirs: &Dirs,
    cwd: &std::path::Path,
    owner: &str,
    exe: &std::path::Path,
    args: &[String],
    child_env: &std::collections::BTreeMap<String, String>,
) -> Option<osdk_core::global_scripts::GlobalDiagnosticContext> {
    use osdk_core::global_scripts::{GlobalDiagnosticContext, GlobalPackageLayout};

    let layout = match owner {
        "npm" => GlobalPackageLayout::NpmPrefix {
            prefix: dirs.npm_global_prefix(),
        },
        "pnpm" => GlobalPackageLayout::PnpmHome {
            home: dirs.pnpm_global_home(),
        },
        _ => return None,
    };
    GlobalDiagnosticContext::from_owner(owner, exe, args, child_env.clone(), cwd, layout)
}

/// Diagnose a global mutation using the context captured before execution.
/// Each entrypoint renders the changed packages and chooses its unknown hints.
fn diagnose_global_scripts(
    dirs: &Dirs,
    context: &osdk_core::global_scripts::GlobalDiagnosticContext,
) -> Option<osdk_core::global_scripts::GlobalDiagnosticReport> {
    use osdk_core::global_scripts::{
        inspect_global_packages, record_diagnostics, GlobalInvocationKind, GlobalPackageScope,
    };
    let invocation = &context.invocation;
    let removes = matches!(invocation.kind, GlobalInvocationKind::Remove);
    if !invocation.global
        || invocation.dry_run
        || !matches!(
            invocation.kind,
            GlobalInvocationKind::Install
                | GlobalInvocationKind::Update
                | GlobalInvocationKind::Remove
        )
    {
        return None;
    }
    // Removal clears disappeared keys across the root, so its report must
    // include every remaining package to preserve their deduplication state.
    let scope = if removes {
        GlobalPackageScope::all()
    } else {
        GlobalPackageScope::from_invocation(invocation)
    };
    let mut report = inspect_global_packages(context, &scope);
    report.packages = record_diagnostics(dirs, context, &report, scope.names.is_none());
    Some(report)
}

/// Reconcile one owner's global bin shims after its process exited. A vanished
/// name is kept when it is still a managed tool's bin; sync errors are warnings
/// and never change the command's exit code.
fn reconcile_after_run(
    ctx: &osdk_core::backend::Ctx,
    registry: &Registry,
    dynamic_report: &ScanReport,
    cwd: &std::path::Path,
    owner: &str,
) {
    let system_enabled = execution::enabled(ctx);
    let is_protected = |name: &str| {
        owning_backend(registry, ctx, cwd, name, dynamic_report, || {
            installed_shim_owner(
                name,
                &shim_claimants(registry, ctx, cwd, name, system_enabled),
            )
        })
        .is_some()
    };
    match osdk_core::shim::sync_owner_global_shims(ctx, owner, is_protected) {
        Ok(outcome) => {
            for name in outcome.added {
                eprintln!(
                    "osdk: {}",
                    osdk_core::t!("msg.global_command_shim_generated", name = name)
                );
            }
            for name in outcome.removed {
                eprintln!("osdk: global command `{name}` removed");
            }
        }
        Err(error) => eprintln!("osdk-shim: failed to sync global bins: {error}"),
    }
}

/// System targets inherit their restored native environment, not osdk's forced roots.
fn run_child_status_with_env(
    exe: &PathBuf,
    args: &[String],
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
) -> i32 {
    #[cfg(windows)]
    {
        exec_environment(exe, args, env, true)
    }
    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new(exe);
        command.args(args);
        command
    };
    #[cfg(not(windows))]
    command.env_clear().envs(env).env_remove("OSDK_SHIM_ACTIVE");
    #[cfg(not(windows))]
    match command.status() {
        Ok(status) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                status
                    .code()
                    .or_else(|| status.signal().map(|signal| 128 + signal))
                    .unwrap_or(1)
            }
            #[cfg(not(unix))]
            {
                status.code().unwrap_or(1)
            }
        }
        Err(error) => {
            eprintln!("osdk-shim: system execution failed: {error}");
            126
        }
    }
}

#[cfg(unix)]
/// Spawn and wait (instead of replacing the process) so the global bins can be
/// reconciled once the package manager exits.
fn run_child_status(
    exe: &PathBuf,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    match Command::new(exe)
        .args(args)
        .envs(env)
        .env_remove("OSDK_SHIM_ACTIVE")
        .status()
    {
        Ok(status) => status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
            .unwrap_or(1),
        Err(error) => {
            eprintln!("osdk-shim: failed to run {}: {error}", exe.display());
            126
        }
    }
}

#[cfg(windows)]
fn windows_command_path(path: &std::path::Path) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    // `GetShortPathNameW` resolves its argument through the MAX_PATH-limited
    // path API, so a longer path fails with ERROR_PATH_NOT_FOUND unless it
    // carries the extended-length prefix. Query with `\\?\`, then strip it
    // again, because `cmd.exe` cannot consume a verbatim path.
    let wide = verbatim_wide(path);
    let required = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if required == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut buffer = vec![0u16; required as usize];
    let written =
        unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if written == 0 || written as usize >= buffer.len() {
        return Err(std::io::Error::last_os_error());
    }
    buffer.truncate(written as usize);
    let short: PathBuf = std::ffi::OsString::from_wide(&buffer).into();
    let short = strip_verbatim_prefix(&short);
    // A volume with 8.3 name creation disabled returns the long path unchanged.
    // `cmd.exe` still cannot address it, so fail with an explanatory error
    // instead of returning a path whose invocation dies as "cannot find path".
    if short.as_os_str().encode_wide().count() >= MAX_COMMAND_PATH_WIDE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "path needs a short name to stay under {MAX_COMMAND_PATH_WIDE} characters, \
                 but 8.3 short names are unavailable on this volume"
            ),
        ));
    }
    Ok(short)
}

/// `cmd.exe` resolves its target through the MAX_PATH-limited Win32 path API.
#[cfg(windows)]
const MAX_COMMAND_PATH_WIDE: usize = 260;

#[cfg(windows)]
const VERBATIM_PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];

/// Encode `path` for the wide path APIs, adding `\\?\` when that is both needed
/// and valid. A UNC path would require `\\?\UNC\...` and a relative path cannot
/// be prefixed at all, so both are passed through unchanged.
#[cfg(windows)]
fn verbatim_wide(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    let is_verbatim = encoded.starts_with(&VERBATIM_PREFIX);
    let is_unc = encoded.starts_with(&[b'\\' as u16, b'\\' as u16]);
    let mut wide = Vec::with_capacity(encoded.len() + VERBATIM_PREFIX.len() + 1);
    if !is_verbatim && !is_unc && path.is_absolute() {
        wide.extend_from_slice(&VERBATIM_PREFIX);
    }
    wide.extend_from_slice(&encoded);
    wide.push(0);
    wide
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: &std::path::Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    match encoded.strip_prefix(&VERBATIM_PREFIX[..]) {
        Some(rest) => std::ffi::OsString::from_wide(rest).into(),
        None => path.to_path_buf(),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;

    #[test]
    fn corepack_package_managers_use_safe_registry_classification() {
        assert_eq!(
            package_manager_for_backend("node", "npm", "22.0.0"),
            Some(PackageManager::Npm)
        );
        assert_eq!(
            package_manager_for_backend("node", "pnpm", "22.0.0"),
            Some(PackageManager::Pnpm)
        );
        assert_eq!(package_manager_for_backend("node", "yarn", "22.0.0"), None);
        assert_eq!(
            package_manager_for_backend("yarn", "yarn", "4.10.3"),
            Some(PackageManager::YarnBerry)
        );
    }

    #[test]
    fn batch_targets_run_through_comspec() {
        let temporary = tempfile::tempdir().unwrap();
        let script = temporary.path().join("fixture with spaces.cmd");
        let output = temporary.path().join("output.txt");
        std::fs::write(
            &script,
            "@echo off\r\n> \"%~dp0output.txt\" echo %~1\r\nexit /b 23\r\n",
        )
        .unwrap();

        let code = exec(
            &script,
            &["forwarded value".into()],
            &std::collections::BTreeMap::new(),
        );

        assert_eq!(code, 23);
        assert_eq!(
            std::fs::read_to_string(output).unwrap().trim(),
            "forwarded value"
        );
    }

    #[test]
    fn batch_targets_forward_standard_streams_and_exit_code() {
        use std::io::Write;
        use std::process::Stdio;

        let temporary = tempfile::tempdir().unwrap();
        let mut long_root = temporary.path().to_path_buf();
        for index in 0..8 {
            long_root.push(format!("segment-{index}-abcdefghijklmnopqrstuvwxyz"));
        }
        std::fs::create_dir_all(&long_root).unwrap();
        let script = long_root.join("stream fixture.cmd");
        assert!(script.as_os_str().encode_wide().count() > 260);
        // `cmd.exe` can only reach a path this long through its 8.3 short name.
        // Volumes created with 8.3 generation disabled cannot produce one, so
        // the contract under test is unobservable there.
        if windows_command_path(&script).is_err() {
            eprintln!(
                "skipping: {} has no 8.3 short name for a >260 character path",
                long_root.display()
            );
            return;
        }
        let stdout_path = temporary.path().join("stdout.txt");
        let stderr_path = temporary.path().join("stderr.txt");
        std::fs::write(
            &script,
            "@echo off\r\nset /p line=\r\necho out:%~1:%line%\r\necho err:%~2 1>&2\r\nexit /b 23\r\n",
        )
        .unwrap();

        let executable = std::env::current_exe().unwrap();
        let mut child = Command::new(executable)
            .arg("--exact")
            .arg("tests::run_batch_target_fixture")
            .arg("--ignored")
            .env("OSDK_SHIM_TEST_BATCH_TARGET", &script)
            .env("OSDK_SHIM_TEST_BATCH_ARG1", "first arg")
            .env("OSDK_SHIM_TEST_BATCH_ARG2", "second arg")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(std::fs::File::create(&stdout_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&stderr_path).unwrap()))
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(b"input\n").unwrap();
        drop(child.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                panic!("batch target stream forwarding timed out after 10 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };

        assert_eq!(status.code(), Some(23));
        let stdout = std::fs::read_to_string(stdout_path).unwrap();
        let stderr = std::fs::read_to_string(stderr_path).unwrap();
        assert!(
            stdout
                .lines()
                .any(|line| line.trim() == "out:first arg:input"),
            "{stdout}"
        );
        assert!(
            stderr.lines().any(|line| line.trim() == "err:second arg"),
            "{stderr}"
        );
    }

    #[test]
    #[ignore = "helper process for the redirected batch-target contract"]
    fn run_batch_target_fixture() {
        let Some(script) = std::env::var_os("OSDK_SHIM_TEST_BATCH_TARGET") else {
            return;
        };
        let first = std::env::var("OSDK_SHIM_TEST_BATCH_ARG1").unwrap();
        let second = std::env::var("OSDK_SHIM_TEST_BATCH_ARG2").unwrap();
        std::process::exit(exec(
            &PathBuf::from(script),
            &[first, second],
            &std::collections::BTreeMap::new(),
        ));
    }
}

#[cfg(test)]
mod resolve_installed_tests {
    use super::*;

    #[test]
    fn an_exact_request_finds_the_same_core_install_with_a_build_number() {
        let temporary = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temporary.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temporary.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temporary.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        for version in ["17.0.10+7", "21.0.5+11"] {
            let root = dirs.install_path("java", version);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(".osdk-complete"), b"").unwrap();
        }
        let ctx = make_ctx(dirs, Platform::current(), Config::default());
        let java = osdk_core::Registry::new().get("java").unwrap();
        // `java = "17.0.10"` and SDKMAN's `java=17.0.10-tem` (-> `temurin-17.0.10`).
        for spec in ["17.0.10", "temurin-17.0.10", "17.0.10+7", "17"] {
            assert_eq!(
                resolve_installed(&ctx, java.as_ref(), spec, false).as_deref(),
                Some("17.0.10+7"),
                "{spec}"
            );
        }
        assert_eq!(
            resolve_installed(&ctx, java.as_ref(), "17.0.11", false),
            None
        );
    }
}

#[cfg(test)]
mod global_diagnostics_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn diagnose_global_scripts_with_env(
        dirs: &Dirs,
        cwd: &std::path::Path,
        owner: &str,
        exe: &std::path::Path,
        args: &[String],
        child_env: &BTreeMap<String, String>,
    ) -> Vec<String> {
        let Some(context) = global_script_context(dirs, cwd, owner, exe, args, child_env) else {
            return Vec::new();
        };
        let Some(report) = diagnose_global_scripts(dirs, &context) else {
            return Vec::new();
        };
        let mut lines: Vec<_> = report
            .packages
            .iter()
            .flat_map(osdk_core::global_scripts::render_diagnostic)
            .collect();
        lines.extend(
            report
                .unknowns
                .iter()
                .map(|unknown| format!("global package diagnosis skipped {unknown}")),
        );
        lines
    }

    fn test_dirs(temp: &std::path::Path) -> Dirs {
        Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.join("config").display().to_string()),
            _ => None,
        })
        .unwrap()
    }

    /// A fake npm whose own install metadata reports `version`. The diagnostic
    /// reads this instead of a Node version or a directory label.
    fn fake_npm(temp: &std::path::Path, version: &str) -> PathBuf {
        let root = temp.join("tools").join("npm");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(
            root.join("package.json"),
            format!("{{\"name\":\"npm\",\"version\":\"{version}\"}}"),
        )
        .unwrap();
        root.join("bin").join("npm")
    }

    fn write_global_package(
        prefix: &std::path::Path,
        name: &str,
        version: &str,
        scripts: &[(&str, &str)],
        bin: Option<&str>,
    ) -> PathBuf {
        let modules = prefix.join(if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        });
        let root = modules.join(name);
        std::fs::create_dir_all(&root).unwrap();
        let scripts = scripts
            .iter()
            .map(|(key, value)| format!("\"{key}\":\"{value}\""))
            .collect::<Vec<_>>()
            .join(",");
        let bin = bin
            .map(|target| {
                format!(
                    ",\"bin\":{{\"{}\":\"{target}\"}}",
                    name.rsplit('/').next().unwrap()
                )
            })
            .unwrap_or_default();
        std::fs::write(
            root.join("package.json"),
            format!(
                "{{\"name\":\"{name}\",\"version\":\"{version}\",\"scripts\":{{{scripts}}}{bin}}}"
            ),
        )
        .unwrap();
        root
    }

    /// Record the resolved source npm writes for a registry install. npm 12
    /// matches `allow-scripts` against this identity, not the manifest name, so
    /// a package without it is reported as an unknown policy.
    fn write_npm_global_lockfile(prefix: &std::path::Path, name: &str, version: &str) {
        let modules = prefix.join(if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        });
        std::fs::create_dir_all(&modules).unwrap();
        let lock = format!(
            "{{\"lockfileVersion\":3,\"packages\":{{\"node_modules/{name}\":{{\"version\":\"{version}\",\"resolved\":\"https://registry.example.test/{name}/-/{name}-{version}.tgz\"}}}}}}"
        );
        std::fs::write(modules.join(".package-lock.json"), lock).unwrap();
    }

    /// A controlled child environment. Every key npm/pnpm consult is pinned so
    /// the test never picks up the developer's real npmrc or environment.
    fn child_env(temp: &std::path::Path, prefix: &std::path::Path) -> BTreeMap<String, String> {
        let home = temp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut env = BTreeMap::new();
        for key in ["HOME", "USERPROFILE"] {
            env.insert(key.into(), home.display().to_string());
        }
        for key in ["npm_config_prefix", "NPM_CONFIG_PREFIX"] {
            env.insert(key.into(), prefix.display().to_string());
        }
        env
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn shared_diagnosis_keeps_the_captured_manager_and_native_root() {
        use osdk_core::global_scripts::GlobalDiagnosticContext;

        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let native_prefix = temp.path().join("native");
        for (prefix, name) in [
            (dirs.npm_global_prefix(), "managed-pkg"),
            (native_prefix.clone(), "native-pkg"),
        ] {
            let root = write_global_package(
                &prefix,
                name,
                "1.0.0",
                &[("postinstall", "node install.js")],
                Some("cli.js"),
            );
            std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
            write_npm_global_lockfile(&prefix, name, "1.0.0");
        }
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &native_prefix);
        let invocation = args(&["install", "-g"]);
        let native =
            GlobalDiagnosticContext::native("npm", &exe, &invocation, env.clone(), temp.path())
                .unwrap();
        let managed =
            global_script_context(&dirs, temp.path(), "npm", &exe, &invocation, &env).unwrap();
        // A child can change manager metadata. Diagnosis must keep the identity
        // captured before execution, just as source capture does.
        std::fs::remove_file(exe.parent().unwrap().parent().unwrap().join("package.json")).unwrap();
        for (context, expected) in [(&native, "native-pkg"), (&managed, "managed-pkg")] {
            let report = diagnose_global_scripts(&dirs, context).unwrap();
            assert_eq!(context.manager.version.as_deref(), Some("12.1.0"));
            assert_eq!(report.packages.len(), 1, "{report:?}");
            assert_eq!(report.packages[0].package.display_name, expected);
            assert!(matches!(
                report.packages[0].policy,
                osdk_core::global_scripts::GlobalScriptPolicy::Blocked { .. }
            ));
            assert!(diagnose_global_scripts(&dirs, context)
                .unwrap()
                .packages
                .is_empty());
        }
    }

    #[test]
    fn generated_global_shim_notice_describes_generation_in_both_languages() {
        use osdk_core::i18n::{interpolate, trl, Lang};

        for (lang, expected) in [
            (Lang::En, "generated global command shim `pkg`"),
            (Lang::Zh, "已生成全局命令垫片 `pkg`"),
        ] {
            let notice = interpolate(
                &trl(lang, "msg.global_command_shim_generated"),
                &[("name", "pkg")],
            );
            assert_eq!(notice, expected);
        }
    }

    #[test]
    fn blocked_script_is_reported_after_a_global_install() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        write_npm_global_lockfile(&prefix, "pkg", "1.0.0");
        let exe = fake_npm(temp.path(), "12.1.0");

        let lines = diagnose_global_scripts_with_env(
            &dirs,
            temp.path(),
            "npm",
            &exe,
            &args(&["install", "-g", "pkg"]),
            &child_env(temp.path(), &prefix),
        );

        assert!(
            lines.iter().any(|line| line.contains("postinstall")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("--allow-scripts=pkg")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("command `pkg`")),
            "a present bin must not be reported as an artifact problem: {lines:?}"
        );
    }

    #[test]
    fn an_allowed_script_is_not_reported() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        write_npm_global_lockfile(&prefix, "pkg", "1.0.0");
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &prefix);
        std::fs::write(
            temp.path().join("home").join(".npmrc"),
            "allow-scripts=pkg\n",
        )
        .unwrap();

        let lines = diagnose_global_scripts_with_env(
            &dirs,
            temp.path(),
            "npm",
            &exe,
            &args(&["install", "-g", "pkg"]),
            &env,
        );

        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn ignore_scripts_is_reported_as_the_override() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("install", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &prefix);
        std::fs::write(
            temp.path().join("home").join(".npmrc"),
            "allow-scripts=pkg\nignore-scripts=true\n",
        )
        .unwrap();

        let lines = diagnose_global_scripts_with_env(
            &dirs,
            temp.path(),
            "npm",
            &exe,
            &args(&["install", "-g", "pkg"]),
            &env,
        );

        assert!(
            lines.iter().any(|line| line.contains("ignore-scripts")),
            "{lines:?}"
        );
    }

    #[test]
    fn an_unchanged_observation_is_not_repeated() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &prefix);
        let install = args(&["install", "-g", "pkg"]);

        let first =
            diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &install, &env);
        assert!(!first.is_empty());
        let second =
            diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &install, &env);
        assert!(second.is_empty(), "repeated identical install: {second:?}");
    }

    #[test]
    fn named_uninstall_preserves_other_packages_diagnostic_state() {
        use osdk_core::global_scripts::load_diagnostic_state;

        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let roots: Vec<_> = ["pkg-a", "pkg-b"]
            .into_iter()
            .map(|name| {
                let root = write_global_package(
                    &prefix,
                    name,
                    "1.0.0",
                    &[("postinstall", "node install.js")],
                    Some("cli.js"),
                );
                std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
                root
            })
            .collect();
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &prefix);
        let diagnose = |items: &[&str]| {
            diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &args(items), &env)
        };

        let first = diagnose(&["install", "-g", "pkg-a", "pkg-b"]);
        for name in ["pkg-a", "pkg-b"] {
            assert!(first.iter().any(|line| line.contains(name)), "{first:?}");
        }
        let before = load_diagnostic_state(&dirs).packages;
        assert_eq!(before.len(), 2);
        let b_key = format!("npm|{}|pkg-b", prefix.display());
        let b_observation = before.get(&b_key).unwrap();
        assert!(diagnose(&["rebuild", "-g", "pkg-b"]).is_empty());

        std::fs::remove_dir_all(&roots[0]).unwrap();
        let removed = diagnose(&["uninstall", "-g", "pkg-a"]);
        assert!(
            removed.is_empty(),
            "unchanged B during uninstall: {removed:?}"
        );
        let after = load_diagnostic_state(&dirs).packages;
        assert_eq!(after.len(), 1, "{after:?}");
        assert_eq!(after.get(&b_key), Some(b_observation));
        let rebuilt = diagnose(&["rebuild", "-g", "pkg-b"]);
        assert!(
            rebuilt.is_empty(),
            "unchanged B after uninstall: {rebuilt:?}"
        );
        assert_eq!(load_diagnostic_state(&dirs).packages, after);
    }

    #[test]
    fn a_same_name_reinstall_with_an_unchanged_bin_is_rechecked() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &prefix);
        let install = args(&["install", "-g", "pkg"]);
        assert!(
            !diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &install, &env)
                .is_empty()
        );

        // A same-name reinstall can leave the command name and the aggregated
        // directory mtime unchanged; the observation itself must still refresh.
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n// rebuilt\n").unwrap();
        let lines =
            diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &install, &env);
        assert!(
            lines.iter().any(|line| line.contains("postinstall")),
            "{lines:?}"
        );
    }

    #[test]
    fn changing_the_policy_clears_the_previous_warning() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        write_npm_global_lockfile(&prefix, "pkg", "1.0.0");
        let exe = fake_npm(temp.path(), "12.1.0");
        let env = child_env(temp.path(), &prefix);
        let install = args(&["install", "-g", "pkg"]);
        let blocked =
            diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &install, &env);
        assert!(!blocked.is_empty());

        // Allowing the package and reinstalling must drop the stale warning.
        std::fs::write(
            temp.path().join("home").join(".npmrc"),
            "allow-scripts=pkg\n",
        )
        .unwrap();
        let allowed =
            diagnose_global_scripts_with_env(&dirs, temp.path(), "npm", &exe, &install, &env);
        assert!(allowed.is_empty(), "{allowed:?}");
    }

    #[test]
    fn version_queries_do_not_scan_packages() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let exe = fake_npm(temp.path(), "12.1.0");

        let lines = diagnose_global_scripts_with_env(
            &dirs,
            temp.path(),
            "npm",
            &exe,
            &args(&["--version"]),
            &child_env(temp.path(), &prefix),
        );

        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn a_non_global_install_does_not_scan_packages() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(temp.path());
        let prefix = dirs.npm_global_prefix();
        let root = write_global_package(
            &prefix,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            Some("cli.js"),
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let exe = fake_npm(temp.path(), "12.1.0");

        let lines = diagnose_global_scripts_with_env(
            &dirs,
            temp.path(),
            "npm",
            &exe,
            &args(&["install", "pkg"]),
            &child_env(temp.path(), &prefix),
        );

        assert!(lines.is_empty(), "{lines:?}");
    }
}
