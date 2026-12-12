//! Version-local npm packages are legacy state, separate from Node ownership.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::runtimes::{managed_node_tools, npm_command, ManagedNodeTools};
use super::*;

use osdk_core::backend::npm_package::load_npm_receipt;
use osdk_core::global_scripts::{
    inspect_global_packages, inspect_osdk_global_packages, render_diagnostic,
    GlobalDiagnosticContext, GlobalDiagnosticReport, GlobalInvocation, GlobalInvocationKind,
    GlobalManagerIdentity, GlobalManagerKind, GlobalPackageLayout, GlobalPackageScope,
    GlobalRequestedPolicy, OsdkInstallPolicy,
};
use osdk_core::inventory::{scan_installs, ScanOptions};
use osdk_core::tool::InstallScope;

mod keep_shared;
pub(super) mod rollback;

#[derive(Debug)]
struct GlobalPackage {
    name: String,
    version: String,
    root: PathBuf,
    bins: BTreeMap<String, String>,
    native: bool,
    registry_package: bool,
}

impl GlobalPackage {
    fn spec(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

fn modules(prefix: &Path) -> PathBuf {
    prefix.join(if cfg!(windows) {
        "node_modules"
    } else {
        "lib/node_modules"
    })
}

fn packages(prefix: &Path) -> Result<Vec<GlobalPackage>> {
    let modules = modules(prefix);
    let entries = match std::fs::read_dir(&modules) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || matches!(name.as_str(), "npm" | "corepack") {
            continue;
        }
        if name.starts_with('@') && entry.path().is_dir() {
            for scoped in std::fs::read_dir(entry.path())? {
                let scoped = scoped?;
                roots.push((
                    format!("{name}/{}", scoped.file_name().to_string_lossy()),
                    scoped.path(),
                ));
            }
        } else {
            roots.push((name, entry.path()));
        }
    }
    let mut out = Vec::new();
    for (expected_name, root) in roots {
        let manifest = root.join("package.json");
        if !manifest.is_file() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest)?)
            .with_context(|| format!("reading {}", manifest.display()))?;
        let name = value["name"].as_str().unwrap_or("");
        let version = value["version"].as_str().unwrap_or("");
        // npm link and npm aliases need not use their manifest name as the
        // installation key. Inventory them for command ownership, but do not
        // turn them into registry reinstall requests.
        let linked = osdk_core::store::dirlink::is_link(&root.symlink_metadata()?)
            || osdk_core::store::dirlink::exists(root.parent().unwrap());
        let registry_package = !linked && name == expected_name;
        if registry_package
            && !matches!(VersionSpec::parse(version), VersionSpec::Exact(ref exact) if exact == version)
        {
            return Err(anyhow!(
                "invalid npm package identity at {}",
                manifest.display()
            ));
        }
        osdk_core::tool::ToolId::parse(&format!("npm:{expected_name}"))?;
        let mut bins = BTreeMap::new();
        if let Some(bin) = value["bin"].as_str() {
            bins.insert(
                name.rsplit('/').next().unwrap().to_string(),
                bin.to_string(),
            );
        } else if let Some(entries) = value["bin"].as_object() {
            for (name, target) in entries {
                let target = target
                    .as_str()
                    .ok_or_else(|| anyhow!("invalid npm bin at {}", manifest.display()))?;
                bins.insert(name.clone(), target.to_string());
            }
        }
        for (name, target) in &bins {
            osdk_core::pipeline::validate_safe_filename("npm bin", name)?;
            let normalized = target.replace('\\', "/");
            if normalized.starts_with('/')
                || normalized.contains(':')
                || normalized.split('/').any(|part| part == "..")
            {
                return Err(anyhow!("unsafe npm bin target at {}", manifest.display()));
            }
        }
        let native = value["gypfile"].as_bool() == Some(true)
            || value["hasInstallScript"].as_bool() == Some(true)
            || root.join("binding.gyp").exists()
            || ["preinstall", "install", "postinstall"]
                .iter()
                .any(|key| value["scripts"][key].is_string());
        out.push(GlobalPackage {
            name: expected_name,
            version: version.into(),
            root,
            bins,
            native,
            registry_package,
        });
    }
    out.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(out)
}

pub(super) fn doctor_node_globals(app: &App) -> Result<()> {
    let shared = packages(&app.ctx.dirs.npm_global_prefix())?;
    let node = app.registry.get("node")?;
    for version in node.list_installed(&app.ctx)? {
        for package in packages(&app.ctx.dirs.install_path("node", &version))? {
            println!(
                "  {}",
                t!(
                    "doctor.node_global",
                    package = package.spec(),
                    version = version,
                    path = package.root.display()
                )
            );
            let duplicate = shared.iter().find(|other| other.name == package.name);
            if let Some(other) = duplicate {
                println!(
                    "    {}",
                    t!(
                        "doctor.node_global_duplicate",
                        package = other.spec(),
                        path = other.root.display()
                    )
                );
            }
            if package.registry_package {
                if duplicate.is_some_and(|other| other.registry_package) {
                    println!(
                        "    osdk node migrate-packages --from {version} --to-global --keep-shared --package {}",
                        package.name
                    );
                }
                println!(
                    "    osdk node migrate-packages --from {version} --to-global --package {}{}",
                    package.name,
                    if package.native {
                        " --allow-scripts"
                    } else {
                        ""
                    }
                );
            } else {
                println!(
                    "    {}",
                    t!("msg.node_migrate_skip_local", package = package.name)
                );
            }
        }
    }
    Ok(())
}

/// Report blocked install scripts and suspicious bin targets for global
/// packages that osdk can see. This is the same read-only inspection the shim
/// runs after a global npm/pnpm install, so `osdk doctor` and the post-install
/// hint never disagree.
///
/// It never edits config, never runs package code, and never changes an exit
/// code. A manager that is not installed is simply not reported; an unreadable
/// package or receipt is reported as unknown instead of being guessed.
pub(super) fn doctor_global_scripts(app: &App) -> Result<()> {
    let cwd = std::env::current_dir()?;
    for manager in ["npm", "pnpm"] {
        if let Some(selected) = select_manager_executable(app, manager, &cwd)? {
            report_native_global_scripts(app, manager, &selected, &cwd);
        }
    }
    report_osdk_global_scripts(app, &cwd);
    Ok(())
}

/// The manager executable doctor evaluates, plus whether it is the copy the
/// shim would actually run.
struct SelectedManager {
    executable: PathBuf,
    /// No version is selected. The shim would refuse to run this manager, so
    /// its policy is only a candidate and must not be presented as current.
    candidate: bool,
}

/// Pick the executable the shim would run for `tool`, using the same routing
/// the shim applies: an explicit standalone selection or execution source,
/// otherwise the selected Node's bundled copy. When nothing is selected the
/// newest installed copy is still inspected, but only as a candidate.
fn select_manager_executable(app: &App, tool: &str, cwd: &Path) -> Result<Option<SelectedManager>> {
    let Some(route) = osdk_core::shim::package_manager_route(&app.registry, &app.ctx, cwd, tool)
    else {
        return Ok(None);
    };
    let manager = osdk_core::shim::package_manager_backend_for_command(tool).unwrap_or(tool);
    let (backend_id, candidate) = match route {
        osdk_core::shim::PackageManagerRoute::Independent => (manager, false),
        osdk_core::shim::PackageManagerRoute::NodeBundled => ("node", false),
        osdk_core::shim::PackageManagerRoute::Unselected => (manager, true),
    };
    if let Some(executable) = manager_bin_from_backend(app, backend_id, tool, cwd)? {
        return Ok(Some(SelectedManager {
            executable,
            candidate,
        }));
    }
    // Nothing is selected and no standalone manager is installed: fall back to
    // the newest installed Node's bundled copy, still as a candidate.
    if candidate && tool == "npm" {
        if let Some(executable) = manager_bin_from_backend(app, "node", tool, cwd)? {
            return Ok(Some(SelectedManager {
                executable,
                candidate,
            }));
        }
    }
    Ok(None)
}

fn manager_bin_from_backend(
    app: &App,
    backend_id: &str,
    command: &str,
    cwd: &Path,
) -> Result<Option<PathBuf>> {
    let Some(version) = select_active_or_latest(app, backend_id, cwd)? else {
        return Ok(None);
    };
    let backend = app.registry.get(backend_id)?;
    let version = ToolVersion::new(backend_id, &version);
    for directory in backend.bin_paths(&app.ctx, &version)? {
        if let Some(path) = find_manager_bin(&directory, command) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn select_active_or_latest(app: &App, tool: &str, cwd: &Path) -> Result<Option<String>> {
    let backend = app.registry.get(tool)?;
    let installed = backend.list_installed(&app.ctx)?;
    if installed.is_empty() {
        return Ok(None);
    }
    let active = osdk_core::version::resolver::resolve_active_config(
        tool,
        cwd,
        &app.ctx.config,
        backend.idiomatic_files(),
    )
    .ok()
    .flatten();
    if let Some(active) = active {
        let expanded = app
            .ctx
            .config
            .expand_alias(tool, &active.spec)
            .unwrap_or(active.spec);
        let spec = if active.is_range {
            VersionSpec::parse_range(&expanded).unwrap_or_else(|_| VersionSpec::parse(&expanded))
        } else {
            VersionSpec::parse(&expanded)
        };
        if let VersionSpec::Exact(version) = &spec {
            if installed.iter().any(|candidate| candidate == version) {
                return Ok(Some(version.clone()));
            }
        }
        let infos: Vec<_> = installed
            .iter()
            .map(osdk_core::version::VersionInfo::stable)
            .collect();
        if let Some(selected) = osdk_core::version::select_version(&spec, &infos) {
            return Ok(Some(selected.version.clone()));
        }
    }
    // `list_installed` is ascending, so the last entry is the newest.
    Ok(installed.into_iter().last())
}

fn find_manager_bin(directory: &Path, name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [
        format!("{name}.cmd"),
        format!("{name}.exe"),
        name.to_string(),
    ];
    #[cfg(not(windows))]
    let candidates = [name.to_string()];
    candidates
        .into_iter()
        .map(|candidate| directory.join(candidate))
        .find(|candidate| candidate.is_file())
}

/// Inspect packages installed directly with the native `npm i -g` / `pnpm add
/// -g` that the shim redirects into osdk's shared global prefix.
fn report_native_global_scripts(app: &App, manager: &str, selected: &SelectedManager, cwd: &Path) {
    let layout = match manager {
        "npm" => GlobalPackageLayout::NpmPrefix {
            prefix: app.ctx.dirs.npm_global_prefix(),
        },
        "pnpm" => GlobalPackageLayout::PnpmHome {
            home: app.ctx.dirs.pnpm_global_home(),
        },
        _ => return,
    };
    // The child environment must match what the shim passes to the manager:
    // the inherited environment plus the global location override.
    let mut child_env: BTreeMap<String, String> = std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    match manager {
        "npm" => {
            child_env.insert(
                "npm_config_prefix".into(),
                layout.root().display().to_string(),
            );
        }
        "pnpm" => {
            child_env.insert("PNPM_HOME".into(), layout.root().display().to_string());
        }
        _ => {}
    }
    let Some(context) = GlobalDiagnosticContext::from_owner(
        manager,
        &selected.executable,
        &[],
        child_env,
        cwd,
        layout,
    ) else {
        return;
    };
    let report = inspect_global_packages(&context, &GlobalPackageScope::all());
    print_global_report(manager, context.layout.root(), &report, selected.candidate);
}

/// Inspect `npm:<package>` tools that osdk installed globally. Their effective
/// policy came from CLI flags and empty isolated npmrc files, so it is read
/// from the install receipt rather than from the user's native configuration.
fn report_osdk_global_scripts(app: &App, cwd: &Path) {
    let Ok(report) = scan_installs(&app.ctx.dirs.installs, &ScanOptions::tolerant()) else {
        return;
    };
    for installed in &report.installs {
        let identity = &installed.manifest.identity;
        if identity.scope != InstallScope::Global || !identity.tool.starts_with("npm:") {
            continue;
        }
        let root = &installed.install_root;
        let receipt = match load_npm_receipt(root) {
            Ok(receipt) => receipt,
            Err(error) => {
                println!(
                    "  {}",
                    t!(
                        "doctor.global_scripts_title",
                        manager = "osdk",
                        path = root.display()
                    )
                );
                println!(
                    "    {}",
                    t!(
                        "doctor.global_scripts_unknown",
                        detail = format!("{} install receipt: {error:#}", identity.tool)
                    )
                );
                continue;
            }
        };
        let kind = if receipt.installer.eq_ignore_ascii_case("pnpm") {
            GlobalManagerKind::Pnpm
        } else {
            GlobalManagerKind::Npm
        };
        let layout = match kind {
            GlobalManagerKind::Npm => GlobalPackageLayout::NpmPrefix {
                prefix: root.clone(),
            },
            GlobalManagerKind::Pnpm => GlobalPackageLayout::PnpmHome {
                home: root.join("pnpm-global"),
            },
        };
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind,
                version: None,
                executable: root.clone(),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Other,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: cwd.to_path_buf(),
            child_env: BTreeMap::new(),
            layout,
        };
        let policy = OsdkInstallPolicy {
            tool: identity.tool.clone(),
            requested: requested_policy(&receipt.build_policy),
        };
        let diagnostic =
            inspect_osdk_global_packages(&context, &policy, &GlobalPackageScope::all());
        if diagnostic.packages.is_empty() {
            println!(
                "  {}",
                t!(
                    "doctor.global_scripts_title",
                    manager = "osdk",
                    path = root.display()
                )
            );
            match empty_global_report(&diagnostic) {
                // Nothing was found under the recorded package root, so the
                // package files really are absent.
                EmptyGlobalReport::Missing => println!(
                    "    {}",
                    t!(
                        "doctor.global_scripts_missing_package",
                        tool = receipt.package,
                        version = identity.version,
                        path = root.display()
                    )
                ),
                // The package root exists but its metadata could not be read.
                // Report the reason instead of claiming the files are gone.
                EmptyGlobalReport::Unreadable => {
                    println!(
                        "    {}",
                        t!(
                            "doctor.global_scripts_no_metadata",
                            tool = receipt.package,
                            version = identity.version,
                            path = root.display()
                        )
                    );
                    for unknown in &diagnostic.unknowns {
                        println!(
                            "    {}",
                            t!("doctor.global_scripts_unknown", detail = unknown)
                        );
                    }
                }
            }
            continue;
        }
        print_global_report("osdk", root, &diagnostic, false);
    }
}

/// What an empty package list from an osdk-owned install actually means.
///
/// A receipt whose package root exists but whose `package.json` could not be
/// read is reported as `unknowns`; that is not the same as the package files
/// being absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyGlobalReport {
    Missing,
    Unreadable,
}

fn empty_global_report(report: &GlobalDiagnosticReport) -> EmptyGlobalReport {
    if report.unknowns.is_empty() {
        EmptyGlobalReport::Missing
    } else {
        EmptyGlobalReport::Unreadable
    }
}

/// Map a receipt's recorded build policy back onto the shared vocabulary. A
/// value this build does not understand stays unknown instead of being guessed.
fn requested_policy(raw: &str) -> GlobalRequestedPolicy {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("deny") {
        return GlobalRequestedPolicy::Deny;
    }
    if raw.eq_ignore_ascii_case("allow-all") {
        return GlobalRequestedPolicy::AllowAll;
    }
    if let Some(rest) = raw.strip_prefix("packages:") {
        let entries: Vec<String> = rest
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect();
        if !entries.is_empty() {
            return GlobalRequestedPolicy::Packages(entries);
        }
    }
    GlobalRequestedPolicy::Unknown(format!("unrecognized build policy `{raw}`"))
}

fn print_global_report(
    manager: &str,
    path: &Path,
    report: &GlobalDiagnosticReport,
    candidate: bool,
) {
    let has_problem = report.packages.iter().any(|package| package.has_problem());
    if !has_problem && report.unknowns.is_empty() {
        return;
    }
    let title = if candidate {
        "doctor.global_scripts_candidate_title"
    } else {
        "doctor.global_scripts_title"
    };
    println!("  {}", t!(title, manager = manager, path = path.display()));
    for diagnostic in &report.packages {
        if !diagnostic.has_problem() {
            continue;
        }
        for line in render_diagnostic(diagnostic) {
            println!("    {line}");
        }
    }
    for unknown in &report.unknowns {
        println!(
            "    {}",
            t!("doctor.global_scripts_unknown", detail = unknown)
        );
    }
}

/// Stage a complete shared prefix so a failed install cannot damage either
/// live copy. Applying a differing duplicate requires selection by package name.
pub(super) fn migrate_to_shared(
    app: &App,
    from: &str,
    selected: &[String],
    keep_shared: bool,
    allow_scripts: bool,
    apply: bool,
) -> Result<()> {
    osdk_core::pipeline::validate_safe_filename("Node version", from)?;
    let source = managed_node_tools(app, from)?;
    let prefix = app.ctx.dirs.npm_global_prefix();
    let _lock = osdk_core::lock::FileLock::acquire(
        app.ctx.dirs.data.join("locks/npm-global-migration.lock"),
    )?;
    if keep_shared {
        let _node_lock = lock_node_migration(app)?;
        return crate::global_npm_use::with_global_npm_state_lock(&app.ctx.dirs, || {
            keep_shared::run(app, from, &source, &prefix, selected, apply)
        });
    }
    let source_packages = packages(&source.prefix)?;
    let target_packages = packages(&prefix)?;
    for name in selected {
        if !source_packages.iter().any(|package| &package.name == name) {
            return Err(anyhow!(
                "no source package `{name}` under {}",
                source.prefix.display()
            ));
        }
    }
    let mut planned = Vec::new();
    let mut conflicts = false;
    println!(
        "{}",
        if apply {
            t!("msg.node_migrate_applying", version = from)
        } else {
            t!("msg.node_migrate_previewing", version = from)
        }
    );
    for package in &source_packages {
        if !selected.is_empty() && !selected.contains(&package.name) {
            continue;
        }
        if !package.registry_package {
            println!(
                "  {}",
                t!("msg.node_migrate_skip_local", package = package.name)
            );
            continue;
        }
        if package.native && !allow_scripts {
            println!(
                "  {}",
                t!(
                    "msg.node_migrate_skip_scripts_shared",
                    package = package.spec(),
                    name = package.name
                )
            );
            continue;
        }
        let existing = target_packages
            .iter()
            .find(|other| other.name == package.name);
        if let Some(other) = existing.filter(|other| other.version != package.version) {
            if !selected.contains(&package.name) {
                println!(
                    "  {}",
                    t!(
                        "msg.node_migrate_duplicate",
                        source = package.version,
                        target = other.version,
                        name = package.name
                    )
                );
                conflicts = true;
                continue;
            }
            println!(
                "  {}",
                t!(
                    "msg.node_migrate_replace",
                    package = package.spec(),
                    version = other.version
                )
            );
        } else {
            println!("  {}", package.spec());
        }
        planned.push(package);
    }
    if planned.is_empty() && !conflicts {
        println!("\n{}", t!("msg.node_migrate_nothing"));
        return Ok(());
    }
    if apply && conflicts {
        return Err(anyhow!(t!("err.node_migrate_select_duplicate")));
    }
    if !planned.is_empty() {
        println!(
            "\n{}",
            t!("msg.node_migrate_target", path = prefix.display())
        );
        if allow_scripts {
            println!("{}", t!("msg.node_migrate_scripts_enabled"));
        }
    }
    if !apply {
        println!(
            "\n{}",
            if conflicts {
                t!("msg.node_migrate_preview_conflicts")
            } else {
                t!("msg.node_migrate_preview_only")
            }
        );
        return Ok(());
    }
    // Replacing one package must not overwrite another package's command.
    let replaced = planned
        .iter()
        .map(|package| package.name.as_str())
        .collect::<BTreeSet<_>>();
    let mut owners = BTreeMap::new();
    for package in target_packages
        .iter()
        .filter(|package| !replaced.contains(package.name.as_str()))
        .chain(planned.iter().copied())
    {
        for name in package.bins.keys() {
            if let Some(previous) = owners.insert(name, &package.name) {
                return Err(anyhow!(
                    "npm command `{name}` is provided by {previous} and {}",
                    package.name
                ));
            }
        }
    }
    std::fs::create_dir_all(app.ctx.dirs.global_packages())?;
    let staging = tempfile::Builder::new()
        .prefix(".npm-migrate-")
        .tempdir_in(app.ctx.dirs.global_packages())?;
    let staged_prefix = staging.path().join("next");
    let preserved_links = copy_prefix(&prefix, &staged_prefix)?;
    let target = ManagedNodeTools {
        bin: source.bin.clone(),
        npm: source.npm.clone(),
        prefix: staged_prefix.clone(),
    };
    let specs = planned
        .iter()
        .map(|package| package.spec())
        .collect::<Vec<_>>();
    let mut args = vec![
        "install",
        "-g",
        if allow_scripts {
            "--ignore-scripts=false"
        } else {
            "--ignore-scripts"
        },
        "--no-audit",
        "--no-fund",
    ];
    args.extend(specs.iter().map(String::as_str));
    npm_command(&target, &args)?;
    verify_migrated(&staged_prefix, &planned)?;
    // Restore original link text only after npm exits. Relative links may be
    // broken in staging and become valid at the final prefix location.
    restore_links(&staged_prefix, &preserved_links)?;
    let previous = staging.path().join("previous");
    let had_previous = prefix.exists();
    if had_previous {
        std::fs::rename(&prefix, &previous)?;
    }
    if let Err(error) = std::fs::rename(&staged_prefix, &prefix) {
        if had_previous {
            if let Err(restore) = std::fs::rename(&previous, &prefix) {
                let backup = staging.keep();
                return Err(anyhow!("publishing npm prefix failed: {error}; restoring failed: {restore}; backup preserved at {}", backup.display()));
            }
        }
        return Err(error.into());
    }
    // Only now may npm remove the legacy files/launchers. Its prefix is pinned
    // explicitly, independent of all injected and persisted defaults.
    let mut args = vec![
        "uninstall",
        "-g",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ];
    args.extend(planned.iter().map(|package| package.name.as_str()));
    if let Err(error) = npm_command(&source, &args) {
        let backup = staging.keep();
        return Err(error.context(format!("shared packages were installed; source cleanup failed. Previous shared prefix backup: {}", backup.display())));
    }
    for package in &planned {
        if package.root.exists() {
            let backup = staging.keep();
            return Err(anyhow!(
                "shared package installed but legacy package still exists: {}; previous shared prefix backup: {}",
                package.root.display(), backup.display()
            ));
        }
    }
    println!("\n{}", t!("msg.node_migrate_shared", count = planned.len()));
    reshim(app)
}

pub(super) fn lock_node_migration(app: &App) -> Result<osdk_core::lock::FileLock> {
    Ok(osdk_core::lock::FileLock::acquire(
        app.ctx.dirs.lock_dir("node").join("migrate-packages.lock"),
    )?)
}

fn canonical_bin_target(package: &GlobalPackage, root: &Path, target: &str) -> Result<PathBuf> {
    let path = std::fs::canonicalize(package.root.join(target.replace('\\', "/")))?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(anyhow!("invalid npm bin target {}", path.display()));
    }
    Ok(path)
}

fn verify_migrated(prefix: &Path, expected: &[&GlobalPackage]) -> Result<()> {
    let actual = packages(prefix)?;
    for package in expected {
        let installed = actual
            .iter()
            .find(|installed| {
                installed.registry_package
                    && installed.name == package.name
                    && installed.version == package.version
            })
            .ok_or_else(|| {
                anyhow!(
                    "npm did not install {} under {}",
                    package.spec(),
                    prefix.display()
                )
            })?;
        if installed.bins != package.bins {
            return Err(anyhow!("npm bin metadata changed for {}", package.spec()));
        }
        let root = std::fs::canonicalize(&installed.root)?;
        for (name, target) in &installed.bins {
            let _target = canonical_bin_target(installed, &root, target)?;
            let launcher = if cfg!(windows) {
                prefix.join(format!("{name}.cmd"))
            } else {
                prefix.join("bin").join(name)
            };
            if !launcher.is_file() {
                return Err(anyhow!(
                    "missing migrated npm launcher {}",
                    launcher.display()
                ));
            }
            #[cfg(unix)]
            if std::fs::canonicalize(&launcher)? != _target {
                return Err(anyhow!(
                    "migrated launcher {} points at another package",
                    launcher.display()
                ));
            }
        }
    }
    Ok(())
}

struct PreservedLink {
    relative: PathBuf,
    link: PathBuf,
    #[cfg(windows)]
    directory: bool,
}

fn copy_prefix(source: &Path, target: &Path) -> Result<Vec<PreservedLink>> {
    std::fs::create_dir_all(target)?;
    let mut preserved = Vec::new();
    if !source.exists() {
        return Ok(preserved);
    }
    if std::fs::symlink_metadata(source)?.file_type().is_symlink() {
        return Err(anyhow!(
            "cannot stage a symlinked npm prefix {}",
            source.display()
        ));
    }
    let canonical_source = std::fs::canonicalize(source)?;
    for entry in walkdir::WalkDir::new(source)
        .min_depth(1)
        .follow_links(false)
    {
        let entry = entry?;
        let to = target.join(entry.path().strip_prefix(source)?);
        if entry.file_type().is_symlink() {
            let link = std::fs::read_link(entry.path())?;
            // npm must never see a staged link into the live prefix or a local
            // project. Keep it aside without copying or modifying its target.
            if link.is_absolute()
                || !std::fs::canonicalize(entry.path())
                    .with_context(|| format!("resolving npm link {}", entry.path().display()))?
                    .starts_with(&canonical_source)
            {
                preserved.push(PreservedLink {
                    relative: entry.path().strip_prefix(source)?.to_owned(),
                    link,
                    #[cfg(windows)]
                    directory: entry.path().is_dir(),
                });
                continue;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, to)?;
            #[cfg(windows)]
            if entry.path().is_dir() {
                std::os::windows::fs::symlink_dir(link, to)?;
            } else {
                std::os::windows::fs::symlink_file(link, to)?;
            }
        } else if entry.file_type().is_dir() {
            std::fs::create_dir_all(to)?;
        } else if entry.file_type().is_file() {
            std::fs::copy(entry.path(), to)?;
        } else {
            return Err(anyhow!("unsupported npm file {}", entry.path().display()));
        }
    }
    Ok(preserved)
}

fn restore_links(prefix: &Path, links: &[PreservedLink]) -> Result<()> {
    for link in links {
        let mut parent = prefix.to_owned();
        for component in link.relative.parent().unwrap().components() {
            parent.push(component);
            match std::fs::symlink_metadata(&parent) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&parent)?;
                }
                _ => {
                    return Err(anyhow!(
                        "npm changed preserved link parent {}",
                        parent.display()
                    ))
                }
            }
        }
        let to = prefix.join(&link.relative);
        match std::fs::symlink_metadata(&to) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(anyhow!("npm replaced preserved link {}", to.display())),
            Err(error) => return Err(error.into()),
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&link.link, &to)?;
        #[cfg(windows)]
        if link.directory {
            std::os::windows::fs::symlink_dir(&link.link, &to)?;
        } else {
            std::os::windows::fs::symlink_file(&link.link, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_manifest_is_not_reported_as_missing_files() {
        let manager = GlobalManagerIdentity {
            kind: GlobalManagerKind::Npm,
            version: None,
            executable: PathBuf::from("/tools/npm"),
        };
        let empty = |unknowns: Vec<String>| GlobalDiagnosticReport {
            manager: manager.clone(),
            packages: Vec::new(),
            unknowns,
        };
        // A root that exists but cannot be read carries an unknown reason.
        assert_eq!(
            empty_global_report(&empty(vec![
                "pkg at /data/global/npm/lib/node_modules/pkg: cannot read package.json: permission denied"
                    .into(),
            ])),
            EmptyGlobalReport::Unreadable
        );
        // No package roots at all is the only case where the files are gone.
        assert_eq!(
            empty_global_report(&empty(Vec::new())),
            EmptyGlobalReport::Missing
        );
    }

    #[test]
    fn requested_policy_reads_recorded_receipt_values() {
        assert_eq!(requested_policy("deny"), GlobalRequestedPolicy::Deny);
        assert_eq!(
            requested_policy("allow-all"),
            GlobalRequestedPolicy::AllowAll
        );
        assert_eq!(
            requested_policy("packages:@scope/a,b"),
            GlobalRequestedPolicy::Packages(vec!["@scope/a".into(), "b".into()])
        );
        // A policy this build does not understand must stay unknown rather than
        // be treated as deny or allow.
        assert!(matches!(
            requested_policy("future-policy"),
            GlobalRequestedPolicy::Unknown(_)
        ));
        assert!(matches!(
            requested_policy("packages:"),
            GlobalRequestedPolicy::Unknown(_)
        ));
    }

    #[test]
    fn inventory_accepts_aliases_without_confusing_manifest_and_install_names() {
        let temp = tempfile::tempdir().unwrap();
        for (name, manifest_name) in [
            ("agentbuddy", "agentbuddy"),
            ("omem-assistant", "@omem-ai/app"),
        ] {
            let root = modules(temp.path()).join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("package.json"),
                serde_json::json!({"name":manifest_name,"version":"0.0.1","bin":{"omem":"dist/cli.js"}}).to_string(),
            ).unwrap();
        }
        let packages = packages(temp.path()).unwrap();
        assert_eq!(packages.len(), 2);
        assert_eq!(packages[0].name, "agentbuddy");
        assert!(packages[0].registry_package);
        assert_eq!(packages[1].name, "omem-assistant");
        assert!(!packages[1].registry_package);
        assert_eq!(packages[1].bins["omem"], "dist/cli.js");
    }

    #[test]
    fn staging_copies_package_bytes_without_aliasing_the_live_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        for name in ["first", "@scope/second"] {
            let root = modules(&source).join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("package.json"),
                serde_json::json!({"name":name,"version":"1.0.0"}).to_string(),
            )
            .unwrap();
            std::fs::write(root.join("payload"), "original").unwrap();
        }
        let target = temp.path().join("target");
        copy_prefix(&source, &target).unwrap();
        assert_eq!(packages(&target).unwrap().len(), 2);
        std::fs::write(modules(&target).join("first/payload"), "changed").unwrap();
        assert_eq!(
            std::fs::read_to_string(modules(&source).join("first/payload")).unwrap(),
            "original"
        );
    }

    #[test]
    fn npm_bin_validation_rejects_both_platforms_path_escapes() {
        for bin in ["../outside", "..\\outside", "/outside", "C:\\outside"] {
            let temp = tempfile::tempdir().unwrap();
            let root = modules(temp.path()).join("example");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("package.json"),
                serde_json::json!({"name":"example","version":"1.0.0","bin":{"example":bin}})
                    .to_string(),
            )
            .unwrap();
            assert!(packages(temp.path()).is_err(), "accepted {bin}");
        }
    }

    fn test_link(target: &Path, link: &Path, directory: bool) {
        #[cfg(unix)]
        {
            let _ = directory;
            std::os::unix::fs::symlink(target, link).unwrap();
        }
        #[cfg(windows)]
        if directory {
            std::os::windows::fs::symlink_dir(target, link).unwrap();
        } else {
            std::os::windows::fs::symlink_file(target, link).unwrap();
        }
    }

    #[test]
    fn staging_preserves_internal_launchers_and_sets_external_links_aside() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir_all(source.join("bin")).unwrap();
        std::fs::write(source.join("entry"), "original").unwrap();
        let internal = Path::new("..").join("entry");
        test_link(&internal, &source.join("bin/example"), false);
        let target = temp.path().join("target");
        copy_prefix(&source, &target).unwrap();
        assert_eq!(
            std::fs::read_link(target.join("bin/example")).unwrap(),
            internal
        );
        std::fs::write(temp.path().join("outside"), "outside").unwrap();
        let external = Path::new("..").join("outside");
        test_link(&external, &source.join("escape"), false);
        let stage = temp.path().join("staging/next");
        let links = copy_prefix(&source, &stage).unwrap();
        assert!(stage.join("escape").symlink_metadata().is_err());
        assert_eq!(links.len(), 1);
        restore_links(&stage, &links).unwrap();
        assert_eq!(std::fs::read_link(stage.join("escape")).unwrap(), external);
        // The relative link must resolve at its final location, not at next/.
        std::fs::remove_dir_all(&source).unwrap();
        std::fs::rename(&stage, &source).unwrap();
        assert_eq!(
            std::fs::read_to_string(source.join("escape")).unwrap(),
            "outside"
        );
    }

    #[test]
    fn staging_hides_linked_projects_and_refuses_to_overwrite_npm_changes() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("package.json"), r#"{"name":"local-project"}"#).unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir_all(modules(&source)).unwrap();
        let relative = modules(Path::new("")).join("local-project");
        test_link(&project, &source.join(&relative), true);
        let inventory = packages(&source).unwrap();
        assert_eq!(inventory.len(), 1);
        assert!(!inventory[0].registry_package);
        let stage = temp.path().join("next");
        let links = copy_prefix(&source, &stage).unwrap();
        assert!(!stage.join(&relative).exists());
        assert_eq!(links.len(), 1);
        // Do not hide a new npm-created package under a restored link.
        std::fs::create_dir_all(stage.join(&relative)).unwrap();
        assert!(restore_links(&stage, &links)
            .unwrap_err()
            .to_string()
            .contains("replaced preserved link"));
        std::fs::remove_dir(stage.join(&relative)).unwrap();
        // Nor traverse a parent npm replaced with a link into a live tree.
        std::fs::remove_dir(modules(&stage)).unwrap();
        test_link(&project, &modules(&stage), true);
        assert!(restore_links(&stage, &links)
            .unwrap_err()
            .to_string()
            .contains("changed preserved link parent"));
        // Remove just the link (remove_dir for a Windows directory symlink).
        #[cfg(unix)]
        std::fs::remove_file(modules(&stage)).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(modules(&stage)).unwrap();
        restore_links(&stage, &links).unwrap();
        assert_eq!(std::fs::read_link(stage.join(&relative)).unwrap(), project);
        assert_eq!(
            std::fs::read_to_string(project.join("package.json")).unwrap(),
            r#"{"name":"local-project"}"#
        );
    }
}
