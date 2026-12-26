//! `list` command handlers (split from commands.rs).

use super::*;
use osdk_core::backend::Ctx;
use osdk_core::version::resolver::ActiveVersion;

pub fn completions(shell: crate::cli::CompletionShell) -> Result<()> {
    let shell = clap_complete::Shell::from(shell);
    const COMPLETION_STACK_SIZE: usize = 8 * 1024 * 1024;

    // Rendered into memory first: clap_complete panics on a failed write, so
    // `osdk completions bash | head` used to end in "generator panicked".
    let script = std::thread::Builder::new()
        .name("osdk-completions".into())
        .stack_size(COMPLETION_STACK_SIZE)
        .spawn(move || {
            use clap::CommandFactory;
            let mut command = crate::cli::Cli::command();
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut command, "osdk", &mut script);
            script
        })
        .context("spawning shell completion generator")?
        .join()
        .map_err(|_| anyhow!("shell completion generator panicked"))?;
    use std::io::Write;
    match std::io::stdout().lock().write_all(&script) {
        // The reader stopped early; nothing is wrong with the script.
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => result.context("writing shell completions"),
    }
}

pub fn list(app: &App, tool: Option<String>) -> Result<()> {
    let backends: Vec<_> = match tool {
        Some(t) => vec![app.registry.get(&t)?],
        None => all_display_backends(app)?,
    };
    let mut any = false;
    for backend in backends {
        let installed = backend.list_installed(&app.ctx)?;
        if installed.is_empty() {
            continue;
        }
        any = true;
        println!("{}:", backend.id());
        for v in installed {
            println!("  {v}");
        }
    }
    if !any {
        println!("{}", t!("msg.no_tools_installed"));
    }
    Ok(())
}

/// All backends to display in list/current: compiled-in backends plus any
/// dynamically-installed inventory-backed backends found on disk or in the
/// merged config.
pub(crate) fn all_display_backends(app: &App) -> Result<Vec<std::sync::Arc<dyn Backend>>> {
    let mut out: Vec<std::sync::Arc<dyn Backend>> = app.registry.all().to_vec();
    let report = dynamic_scan_report(app)?;
    for id in osdk_core::shim::configured_and_installed_dynamic_ids(&app.ctx, &report) {
        out.push(app.registry.get(&id)?);
    }
    out.sort_by(|left, right| left.id().cmp(right.id()));
    out.dedup_by(|left, right| left.id() == right.id());
    Ok(out)
}

pub async fn list_remote(app: &mut App, tool: String, filter: Option<String>) -> Result<()> {
    apply_source_override(app, &tool);
    let backend = app.registry.get(&tool)?;
    let versions = backend.list_remote_versions(&app.ctx).await?;
    // Android platform-ish families publish an API level that the package name
    // does not always reveal, and the mismatch is a real trap: `android-36.1`
    // is API 36.1, not API 36, so a project needing exactly 36 that reads this
    // list has no way to tell the two apart. Annotate them.
    let api_levels = android_api_levels(app, backend.id()).await;
    let mut count = 0;
    for v in &versions {
        if !v.stable {
            continue;
        }
        if let Some(f) = &filter {
            if !v.version.starts_with(f.as_str()) {
                continue;
            }
        }
        let lts = v
            .lts
            .as_deref()
            .map(|l| format!(" (LTS: {l})"))
            .unwrap_or_default();
        let api = api_levels
            .get(&v.version)
            .map(|level| format!(" (API {level})"))
            .unwrap_or_default();
        println!("{}{}{}", v.version, api, lts);
        count += 1;
    }
    if count == 0 {
        println!("{}", t!("msg.no_matching_versions"));
    }
    Ok(())
}

/// Map each Android package version to the API level its manifest declares.
///
/// Empty for every non-Android backend and for the Android families that publish
/// no `<type-details>` (`build-tools`, `platform-tools`, ...), so callers can
/// annotate unconditionally.
///
/// Constructs `AndroidBackend` directly rather than widening the `Backend`
/// trait: a new trait method enters the vtable of all backends and is therefore
/// retained in `osdk-shim`, whose binary size is a guarded budget. This is the
/// same approach the android doctor, licence and preflight paths take.
///
/// Best-effort: a manifest that cannot be fetched yields no annotations rather
/// than failing the listing, which still has the versions the user asked for.
pub(crate) async fn android_api_levels(
    app: &App,
    backend_id: &str,
) -> std::collections::BTreeMap<String, String> {
    use osdk_core::backend::android::{AndroidBackend, ID_PREFIX, SUPPORTED_FAMILIES};

    let Some(family) = backend_id.strip_prefix(ID_PREFIX) else {
        return Default::default();
    };
    let Some(family) = SUPPORTED_FAMILIES
        .iter()
        .find(|candidate| **candidate == family)
    else {
        return Default::default();
    };
    let android = AndroidBackend::new(family);
    let Ok(manifest) = android.manifest(&app.ctx).await else {
        return Default::default();
    };
    manifest
        .family(family)
        .into_iter()
        .filter_map(|package| {
            package
                .api
                .api_level
                .as_ref()
                .map(|level| (package.version(), level.clone()))
        })
        .collect()
}

pub fn current(app: &App, tool: Option<String>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let backends: Vec<_> = match &tool {
        Some(t) => vec![app.registry.get(t)?],
        None => all_display_backends(app)?,
    };
    let mut any = false;
    for backend in backends {
        let selection = if tool.is_some() {
            osdk_core::execution::resolve(&app.ctx, backend.as_ref(), &cwd)?
        } else {
            osdk_core::execution::resolve_for_directory(
                &app.ctx,
                &app.registry,
                backend.as_ref(),
                &cwd,
                None,
            )?
        };
        let overridden = overridden_declarations(&selection.evidence);
        match selection.target {
            Some(osdk_core::execution::ExecutionTarget::System(system)) => println!(
                "{} {} (system: {})",
                backend.id(),
                system.version.as_deref().unwrap_or("unknown; not probed"),
                system.executable.display()
            ),
            Some(osdk_core::execution::ExecutionTarget::Managed(active)) => {
                let (spec, missing) = current_spec(&app.ctx, backend.as_ref(), &active);
                let suffix = if missing {
                    format!(" [{}]", t!("label.not_installed"))
                } else {
                    String::new()
                };
                println!(
                    "{} {spec} ({}){suffix}",
                    backend.id(),
                    describe_origin(&active.source)
                );
            }
            None => {
                if let Some(request) =
                    osdk_core::shim::dynamic_request_from_config(&app.ctx, backend.id())
                {
                    println!("{} {} (config value)", backend.id(), request.spec);
                } else if !overridden.is_empty() {
                    println!("{} (no applicable declaration)", backend.id());
                } else {
                    continue;
                }
            }
        }
        any = true;
        print_overridden(&overridden);
    }
    // Excluded entries are reported here rather than omitted. A tool that is
    // in the config yet absent from `current` otherwise looks like a mistake in
    // the config; naming the restriction shows the filter did its job.
    for (tool, restriction) in &app.ctx.config.excluded_tools {
        any = true;
        println!(
            "{} {}",
            tool,
            t!("msg.excluded_by_platform", restriction = restriction)
        );
    }
    if !any {
        println!("{}", t!("msg.no_active"));
    }
    Ok(())
}

/// Keep both the declared spelling for `current` and the concrete version for
/// `where`. Matching a Rust registration can require a rustup lookup.
fn choose_installed_spec(
    ctx: &Ctx,
    active: &ActiveVersion,
    installed: &[String],
) -> (String, Option<String>) {
    for candidate in active.candidates() {
        let spec = active
            .expand_alias(&ctx.config, candidate)
            .unwrap_or_else(|_| candidate.to_string());
        if let Some(version) = osdk_core::version::installed_match(
            ctx,
            &active.tool,
            &spec,
            active.is_range,
            installed,
        ) {
            return (candidate.to_owned(), Some(version));
        }
    }
    (active.spec.clone(), None)
}

/// Keep the selected spelling, even when an alias or prefix matches a concrete install.
/// A completion marker counts for tools without launchers (e.g. Android platforms).
fn current_spec(ctx: &Ctx, backend: &dyn Backend, active: &ActiveVersion) -> (String, bool) {
    // A dynamic package can belong to the project and have no managed inventory.
    // Only list its versions if an asdf fallback already requires the lookup.
    let dynamic = backend.id().contains(':');
    if dynamic && active.fallbacks.is_empty() {
        return (active.spec.clone(), false);
    }
    let Ok(installed) = backend.list_installed(ctx) else {
        return (active.spec.clone(), false);
    };
    let (spec, version) = choose_installed_spec(ctx, active, &installed);
    // A config key can itself stand for a dynamic request. LTS membership
    // needs catalogue metadata, which this local listing does not fetch.
    let missing = version.is_none()
        && !dynamic
        && active
            .expand_alias(&ctx.config, &spec)
            .is_ok_and(|selector| {
                !selector.contains(':')
                    && !matches!(
                        VersionSpec::parse(&selector),
                        VersionSpec::System | VersionSpec::Lts(_)
                    )
            });
    (spec, missing)
}

/// The declarations that lost to the selected one, as readable lines.
///
/// `current` used to print the raw selection evidence as a JSON array above
/// every tool -- including the common case of a single declaration, where it
/// said nothing the next line did not. Only a choice between several
/// declarations is worth explaining, so only the losers are listed, indented
/// under the tool. The full structured record stays on `current TOOL --sources
/// --json`.
fn overridden_declarations(
    evidence: &[osdk_core::version::resolver::SelectionEvidence],
) -> Vec<String> {
    evidence
        .iter()
        .filter(|entry| entry.status != "winner")
        .map(|entry| {
            let place = entry
                .path
                .as_ref()
                .map(|path| format!("{} in {}", entry.field, path.display()))
                .unwrap_or_else(|| entry.field.clone());
            format!("  {}: {place} ({})", entry.status, entry.reason)
        })
        .collect()
}

fn print_overridden(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

/// Which withheld command `where --bins` should name in its recovery hint.
///
/// A conda prefix holds the whole solved closure, so the first withheld name is
/// usually an unrelated dependency's tool: `conda:mysql` would offer `c_rehash`,
/// an OpenSSL helper the user never asked for. Prefer a name that shares the
/// requested package's prefix -- for `mysql` those are the `mysql*` commands its
/// components own -- and fall back to a placeholder instead of naming something
/// unrelated. Other backends keep the first withheld name; their installs hold
/// one tool, not a closure.
fn withheld_example<'a>(tool: &str, names: &'a [&str]) -> &'a str {
    let Some(package) = tool.strip_prefix("conda:") else {
        return names.first().copied().unwrap_or("<command>");
    };
    names
        .iter()
        .copied()
        .find(|name| name.starts_with(package))
        .unwrap_or("<command>")
}

/// Whether the effective declaration for `tool` came from the user config.
///
/// A recovery hint has to write to the same layer that selected the version: a
/// globally installed tool recovered with a project-level `config set` looks
/// fixed only while inside that project. The `where -g` flag cannot answer
/// this -- it is npm-only -- so read the provenance of the merged entry.
fn selected_from_user_config(config: &osdk_core::config::Config, tool: &str) -> bool {
    matches!(
        config.tool_origin(tool),
        Some(osdk_core::config::ToolConfigOrigin::GlobalConfig(_))
    )
}

/// The recovery hint for a withheld command, scoped to the selecting layer.
fn expose_hint(config: &osdk_core::config::Config, tool: &str, example: &str) -> String {
    format!(
        "  expose one with `osdk config set {}shims.{tool}.expose \"{example}\"`",
        if selected_from_user_config(config, tool) {
            "-g "
        } else {
            ""
        }
    )
}

pub fn where_cmd(app: &App, tool: String, global: bool, bins: bool) -> Result<()> {
    let operand = osdk_core::tool::ToolSpecParts::parse(&tool)?;
    let literal = operand.selector.filter(|selector| !selector.is_empty());
    let explicit_spec = literal.is_some();
    let req = if global {
        resolve_explicit_request(
            app,
            &tool,
            &app.ctx.config.global_tool_configs,
            &app.ctx.config.global_tools,
        )?
    } else {
        resolve_explicit_request(
            app,
            &tool,
            &app.ctx.config.tool_configs,
            &app.ctx.config.tools,
        )?
    };
    let backend = app.registry.get(&req.backend)?;
    if global && !req.backend.starts_with("npm:") {
        anyhow::bail!("--global is only supported for npm:<package> where requests");
    }
    if !explicit_spec && !global && osdk_core::execution::enabled(&app.ctx) {
        if let Some(osdk_core::execution::ExecutionTarget::System(target)) =
            osdk_core::execution::resolve(&app.ctx, backend.as_ref(), &std::env::current_dir()?)?
                .target
        {
            println!(
                "{}",
                if bins {
                    target.bin_dir()
                } else {
                    &target.executable
                }
                .display()
            );
            return Ok(());
        }
    }
    let npm_backend = osdk_core::backend::npm_package::NpmPackageBackend::from_id(backend.id());
    let mut selected_npm = None;
    let version = if let Some(npm) = npm_backend.as_ref() {
        if global {
            let selected = select_global_npm_version(app, &req, explicit_spec)?;
            let version = selected.version.clone();
            selected_npm = Some(selected);
            version
        } else {
            let hint = npm_scope_hint(&req, false);
            let installed = npm.list_installed_identities_for(&app.ctx, &hint)?;
            let requested = if !matches!(req.spec, VersionSpec::Exact(_)) {
                osdk_core::shim::dynamic_request_from_config(&app.ctx, backend.id())
                    .map(|request| request.spec)
                    .unwrap_or(req.spec.clone())
            } else {
                req.spec.clone()
            };
            let selected = select_installed_npm_identity(backend.id(), &requested, installed)?;
            let version = selected.version.clone();
            selected_npm = Some(selected);
            version
        }
    } else {
        let installed = backend.list_installed(&app.ctx)?;
        let registered = match (backend.id(), literal.as_deref()) {
            ("rust", Some(name)) => {
                osdk_core::version::installed_registration_name(name, &installed)
            }
            _ => None,
        };
        if let Some(literal) = literal.filter(|literal| {
            registered.is_some()
                || !matches!(req.spec, VersionSpec::Latest | VersionSpec::System)
                || (backend.id() == "rust" && literal.trim().eq_ignore_ascii_case("stable"))
        }) {
            // An explicit `tool@<selector>` asks about that selector among the
            // installed versions; it must never silently answer with the active
            // project/global version (previously `where java@21.0.12.1+1` printed
            // the path of the globally configured java@26).
            let pin = registered.map(|name| VersionSpec::Pinned(name.to_owned()).to_string());
            let selector = pin.as_deref().unwrap_or(&literal);
            let selected = osdk_core::version::installed_match(
                &app.ctx,
                backend.id(),
                selector,
                false,
                &installed,
            );
            selected.ok_or_else(|| anyhow!("{}@{} is not installed", req.backend, literal))?
        } else {
            let cwd = std::env::current_dir()?;
            let dynamic_request =
                osdk_core::shim::dynamic_request_from_config(&app.ctx, backend.id());
            let active = osdk_core::version::resolver::resolve_active_config(
                backend.id(),
                &cwd,
                &app.ctx.config,
                backend.idiomatic_files(),
            )?;
            let selected = if let Some(active) = active {
                let (spec, version) = choose_installed_spec(&app.ctx, &active, &installed);
                // Preserve alias errors on the chosen declaration.
                active.expand_alias(&app.ctx.config, &spec)?;
                version
            } else if let Some(request) = dynamic_request {
                osdk_core::version::installed_match(
                    &app.ctx,
                    backend.id(),
                    &request.spec.to_string(),
                    false,
                    &installed,
                )
            } else {
                installed.into_iter().last()
            };
            selected.ok_or_else(|| anyhow!("{} is not installed", req.backend))?
        }
    };
    let dir = if let Some(npm) = npm_backend {
        let selected = selected_npm
            .take()
            .expect("npm selection retains its complete install identity");
        npm.where_install_root_for(&app.ctx, &selected)?
    } else if backend.id().contains(':') {
        let mut selected = ToolVersion::new(backend.id(), &version);
        selected.options = req.options.clone();
        let request = exact_request_for_version(&selected);
        let report = app.dynamic_scan_report()?;
        Some(
            osdk_core::shim::validated_dynamic_install(&app.ctx, &report, &request, &version)?
                .install_root()
                .to_path_buf(),
        )
    } else {
        let path = app.ctx.dirs.install_path(backend.id(), &version);
        path.exists().then_some(path)
    };
    let Some(dir) = dir else {
        return Err(anyhow!("{}@{} is not installed", backend.id(), version));
    };
    println!("{}", dir.display());
    if bins {
        let mut selected = ToolVersion::new(backend.id(), &version);
        selected.options = req.options.clone();
        // Report the decision that shim generation will actually make, config
        // included -- a preview that ignored `include` would contradict the
        // shims the very next `reshim` produces.
        let present =
            osdk_core::backend::bin_names_in_dirs(&backend.bin_paths(&app.ctx, &selected)?);
        let published = app
            .dynamic_scan_report()
            .and_then(|report| {
                routed_bin_names_for_version(&app.ctx, &report, backend.as_ref(), &selected)
            })
            .unwrap_or_else(|_| backend.bin_names(&app.ctx, &selected).unwrap_or_default());
        let withheld: Vec<&String> = present
            .iter()
            .filter(|name| !published.contains(name))
            .collect();

        println!("published ({}): {}", published.len(), published.join(", "));
        if withheld.is_empty() {
            println!("withheld (0):");
        } else {
            let names: Vec<&str> = withheld.iter().map(|name| name.as_str()).collect();
            println!("withheld ({}): {}", names.len(), names.join(", "));
            // Point at the per-tool `expose`, never the global `include`.
            // `include` is an allowlist over every tool, so the old advice
            // recovered one command by withholding all the others -- 646 shims
            // down to zero (docs/bugs/008).
            //
            // The scope of the command has to match the scope of the
            // declaration that selected this version. A globally installed tool
            // recovered by a project-level `config set` looks fixed until you
            // leave the project, where the global selection still has no entry
            // (docs/bugs/008).
            println!(
                "{}",
                expose_hint(
                    &app.ctx.config,
                    backend.id(),
                    withheld_example(backend.id(), &names)
                )
            );
        }
    }
    Ok(())
}

/// Source discovery is explicit so existing `current` output stays compatible.
pub fn current_sources(app: &App, tool: &str, json: bool, probe: bool) -> Result<()> {
    let backend = app.registry.get(tool)?;
    let cwd = std::env::current_dir()?;
    let report =
        osdk_core::execution::diagnostics::inspect(&app.ctx, backend.as_ref(), &cwd, probe);
    let value = serde_json::to_value(&report)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{} — {}", report.tool, report.project.display());
        println!("Configured order: {}", value["configured_order"]);
        println!("Effective order: {}", value["effective_order"]);
        println!("Resolution: {}", report.resolution_status);
        if let Some(selected) = value["selected"].as_object() {
            println!("Selection: {}", serde_json::to_string(selected)?);
        }
        println!("\nSource inventory (file presence is not a declaration):");
        for source in value["sources"].as_array().expect("serialized inventory") {
            println!(
                "  {} [{}; rank {}] {}",
                source["source"].as_str().unwrap(),
                source["state"].as_str().unwrap(),
                source["rank"],
                source["reason"].as_str().unwrap()
            );
            for location in source["locations"].as_array().unwrap() {
                println!(
                    "    {} {}",
                    if location["file_exists"] == true {
                        "file"
                    } else {
                        "absent"
                    },
                    location["path"].as_str().unwrap()
                );
            }
        }
        println!("\nResolution evidence:");
        for evidence in &report.evidence {
            println!(
                "  {} {}#{} — {}",
                evidence.status,
                evidence
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                evidence.field,
                evidence.reason
            );
        }
        for note in &report.notes {
            println!("{note}");
        }
        if !report.inventory_complete {
            println!("Inventory incomplete; unknown sources must not be read as missing.");
        }
        if let Some(error) = &report.error {
            println!("Error: {error}");
        }
    }
    if report.error.is_some() {
        anyhow::bail!("tool source diagnostics failed; see the report");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{expose_hint, withheld_example};

    fn config_with(
        user: &str,
        project: Option<&str>,
    ) -> (tempfile::TempDir, osdk_core::config::Config) {
        let temporary = tempfile::tempdir().unwrap();
        let user_config = temporary.path().join("config.toml");
        std::fs::write(&user_config, user).unwrap();
        let start = if let Some(project) = project {
            let root = temporary.path().join("project");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("osdk.toml"), project).unwrap();
            root
        } else {
            temporary.path().to_path_buf()
        };
        let config = osdk_core::config::Config::load(&user_config, &start).unwrap();
        (temporary, config)
    }

    /// A globally selected tool must be recovered in the user config, or the
    /// project-level `config set` silently stops working outside the project.
    /// `where -g` cannot tell us this (it is npm-only), so the hint reads the
    /// provenance of the merged entry.
    #[test]
    fn a_globally_selected_tool_gets_a_global_recovery_hint() {
        let (_temporary, config) = config_with("[tools]\n\"conda:m2-base\" = \"2022.6.1\"\n", None);
        let hint = expose_hint(&config, "conda:m2-base", "make");
        assert!(
            hint.contains("osdk config set -g shims.conda:m2-base.expose \"make\""),
            "{hint}"
        );
    }

    /// A project declaration keeps the project-scoped spelling.
    #[test]
    fn a_project_selected_tool_keeps_the_project_recovery_hint() {
        let tools = "[tools]\n\"conda:m2-base\" = \"2022.6.1\"\n";
        let (_temporary, config) = config_with(tools, Some(tools));
        let hint = expose_hint(&config, "conda:m2-base", "make");
        assert!(
            hint.contains("osdk config set shims.conda:m2-base.expose \"make\""),
            "{hint}"
        );
        assert!(
            !hint.contains(" -g "),
            "a project selection must not get -g: {hint}"
        );
    }

    /// The hint names a command the user can connect to what they asked for,
    /// not the first unrelated closure entry. The old `conda:mysql` output
    /// offered `c_rehash`, which belongs to OpenSSL. See docs/bugs/006.
    #[test]
    fn a_conda_hint_prefers_a_command_from_the_requested_package() {
        let names = ["c_rehash", "mysql", "mysqladmin", "mysqld"];
        assert_eq!(withheld_example("conda:mysql", &names), "mysql");
    }

    /// With nothing related withheld, the hint keeps a placeholder rather than
    /// recommending a dependency's command as if it were the package's own.
    #[test]
    fn a_conda_hint_does_not_name_an_unrelated_dependency() {
        let names = ["c_rehash", "xmllint", "zstd"];
        assert_eq!(withheld_example("conda:clang", &names), "<command>");
    }

    /// Other backends install one tool, so their withheld list is not a mixed
    /// closure; the first name stays a useful example.
    #[test]
    fn a_non_conda_hint_keeps_the_first_withheld_command() {
        let names = ["alpha", "beta"];
        assert_eq!(withheld_example("npm:some-tool", &names), "alpha");
    }
}
