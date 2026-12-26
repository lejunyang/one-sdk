//! Bounded project discovery and ownership, before CLI selection.
use super::*;
use crate::config::{DepsConfig, DepsProviderEntry};
use crate::error::{Error, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ProjectEntry {
    pub relative: String,
    pub source: String,
    pub project: DetectedProject,
    pub config: ProviderConfig,
    pub unit: Option<super::workspace::WorkspaceUnit>,
    /// Lockfiles of other installers inside this workspace member, set aside
    /// because the shared installation owns the member. Reported, never used.
    pub ignored_locks: Vec<IgnoredLock>,
}

/// A lockfile found in a native workspace member that belongs to a different
/// installer than the workspace's own, such as a `package-lock.json` kept for a
/// separate npm deployment of one pnpm member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredLock {
    pub provider: String,
    pub ecosystem: Ecosystem,
    pub path: PathBuf,
}
impl IgnoredLock {
    pub fn note(&self, workspace: &str) -> String {
        format!(
            "{} belongs to `{}` and is ignored: the shared {workspace} workspace installation owns this member",
            self.path.display(),
            self.provider
        )
    }
}

/// What a directory's manifests and lockfiles decide.
#[derive(Debug, Default)]
pub struct Ownership {
    pub projects: Vec<DetectedProject>,
    pub ignored_locks: Vec<IgnoredLock>,
}
impl ProjectEntry {
    pub fn id(&self) -> String {
        format!("//{}:{}", self.relative, self.project.provider)
    }
}

impl TryFrom<&DepsProviderEntry> for ProviderConfig {
    type Error = Error;
    fn try_from(entry: &DepsProviderEntry) -> Result<Self> {
        let timeout = entry
            .timeout
            .as_deref()
            .map(|text| {
                crate::tasks::tree::parse_duration(text)
                    .ok_or_else(|| Error::config("invalid deps timeout"))
            })
            .transpose()?;
        Ok(Self {
            auto: entry.auto,
            sources: entry.sources.clone().unwrap_or_default(),
            sources_explicit: entry.sources.is_some(),
            config_sources: Vec::new(),
            project_tools: BTreeMap::new(),
            project_config: None,
            project_context: String::new(),
            offline: false,
            outputs: entry.outputs.clone().unwrap_or_default(),
            outputs_explicit: entry.outputs.is_some(),
            run: entry.run.clone(),
            timeout,
            env: entry.env.clone(),
            dir: entry.dir.clone(),
            depends: entry.depends.clone(),
            registries: entry.registries.clone(),
            allow_build_from_source: entry.allow_build_from_source,
        })
    }
}

/// The root configuration supplies defaults, while project declarations override
/// individual fields. Arrays replace, env merges, and false remains an override.
pub fn project_providers(
    defaults: &DepsConfig,
    declarations: &[&crate::config::DepsProject],
) -> Result<BTreeMap<String, DepsProviderEntry>> {
    let mut entries = defaults.providers.clone();
    let mut overrides: BTreeMap<String, toml::Value> = BTreeMap::new();
    for declaration in declarations {
        for (id, value) in &declaration.providers {
            if let Some(prior) = overrides.insert(id.clone(), value.clone()) {
                if prior != *value {
                    return Err(Error::config(format!(
                        "overlapping deps.projects declarations conflict for `{id}`"
                    )));
                }
            }
        }
    }
    for (id, value) in overrides {
        let mut base = toml::Value::try_from(entries.get(&id).cloned().unwrap_or_default())
            .map_err(|e| Error::config(e.to_string()))?;
        merge(&mut base, value);
        let entry = base.try_into().map_err(|e: toml::de::Error| {
            Error::config(format!("deps.projects.{id}: {}", e.message()))
        })?;
        entries.insert(id, entry);
    }
    for disabled in project_disable(defaults, declarations)? {
        entries.remove(&disabled);
    }
    Ok(entries)
}

fn project_disable(
    defaults: &DepsConfig,
    declarations: &[&crate::config::DepsProject],
) -> Result<Vec<String>> {
    let mut disabled = defaults.disable.clone();
    let mut prior = None;
    for declaration in declarations {
        if let Some(list) = &declaration.disable {
            if prior.is_some_and(|prior| prior != list) {
                return Err(Error::config("overlapping project disable lists conflict"));
            }
            prior = Some(list);
            disabled = list.clone();
        }
    }
    Ok(disabled)
}

fn owned_path(base: &Path, value: &str) -> String {
    let value = if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        PathBuf::from(value.replace('\\', "/"))
    };
    let path = if value.is_absolute() {
        value
    } else {
        base.join(value)
    };
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized.to_string_lossy().into_owned()
}

fn merge(base: &mut toml::Value, value: toml::Value) {
    match (base, value) {
        (toml::Value::Table(base), toml::Value::Table(value)) => {
            for (key, value) in value {
                if let Some(prior) = base.get_mut(&key) {
                    merge(prior, value);
                } else {
                    base.insert(key, value);
                }
            }
        }
        (base, value) => *base = value,
    }
}

pub fn catalog(root: &Path, config_path: &Path, config: &DepsConfig) -> Result<Vec<ProjectEntry>> {
    let root = root.canonicalize().map_err(|e| Error::io(root, e))?;
    let canonical_config = config_path
        .canonicalize()
        .map_err(|e| Error::io(config_path, e))?;
    let config_path = canonical_config.as_path();
    let mut directories: BTreeMap<PathBuf, (String, String)> = BTreeMap::new();
    directories.insert(root.clone(), (String::new(), "configuration root".into()));
    let patterns: Vec<String> = config
        .roots
        .iter()
        .chain(config.projects.keys())
        .filter(|p| p.as_str() != ".")
        .cloned()
        .collect();
    for expanded in expand_roots(&root, &patterns, "deps roots/projects")? {
        let canonical = expanded
            .directory
            .canonicalize()
            .map_err(|e| Error::io(&expanded.directory, e))?;
        if !canonical.starts_with(&root) {
            return Err(Error::config("deps project escapes configuration root"));
        }
        directories
            .entry(canonical)
            .or_insert((expanded.relative, expanded.pattern));
    }
    // Compatibility for a provider's declared nested directory: discovery and
    // execution agree about the manifest it owns.
    for entry in config.providers.values() {
        if let Some(dir) = &entry.dir {
            let path = effective_cwd(&root, Some(dir));
            let canonical = path.canonicalize().map_err(|e| Error::io(&path, e))?;
            if !canonical.starts_with(&root) {
                return Err(Error::config("deps.dir escapes configuration root"));
            }
            let relative = canonical
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            directories
                .entry(canonical)
                .or_insert((relative, "provider dir".into()));
        }
    }
    let mut units = Vec::new();
    for directory in directories.keys() {
        units.extend(super::workspace::detect(directory)?);
    }
    for unit in &units {
        for member in &unit.members {
            let relative = member
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            directories.entry(member.clone()).or_insert((
                relative,
                format!("native {} workspace {}", unit.provider, unit.root.display()),
            ));
        }
    }
    let mut result = Vec::new();
    for (directory, (relative, source)) in directories {
        let declarations: Vec<_> = config
            .projects
            .iter()
            .filter(|(pattern, _)| path_matches(pattern, &relative))
            .map(|(_, d)| d)
            .collect();
        let mut defaults = config.clone();
        for unit in units
            .iter()
            .filter(|unit| unit.members.contains(&directory))
        {
            let relative = unit
                .root
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let root_declarations: Vec<_> = config
                .projects
                .iter()
                .filter(|(pattern, _)| path_matches(pattern, &relative))
                .map(|(_, d)| d)
                .collect();
            let root_entries = project_providers(config, &root_declarations)?;
            if let Some(entry) = root_entries.get(&unit.provider) {
                defaults
                    .providers
                    .insert(unit.provider.clone(), entry.clone());
            }
        }
        let mut disabled = project_disable(&defaults, &declarations)?;
        let mut entries = project_providers(&defaults, &declarations)?;
        let local_path = crate::config::PROJECT_CONFIG_NAMES
            .iter()
            .map(|name| directory.join(name))
            .find(|path| path.is_file() && path != config_path);
        let mut config_sources = vec![config_path.to_path_buf()];
        if let Some(path) = &local_path {
            let mut unfiltered = defaults.clone();
            unfiltered.disable.clear();
            let declarations_without_disable: Vec<_> = declarations
                .iter()
                .map(|declaration| {
                    let mut declaration = (*declaration).clone();
                    declaration.disable = None;
                    declaration
                })
                .collect();
            let refs: Vec<_> = declarations_without_disable.iter().collect();
            let all_entries = project_providers(&unfiltered, &refs)?;
            (entries, disabled) = crate::config::inheritance::local_deps(
                path,
                config_path,
                &all_entries,
                &disabled,
                None,
            )?;
            config_sources.extend(crate::config::inheritance::sources(path, None)?);
        }
        config_sources.sort();
        config_sources.dedup();
        let configs: BTreeMap<String, ProviderConfig> = entries
            .iter()
            .filter(|(id, entry)| {
                entry.dir.as_deref().is_none_or(|dir| {
                    effective_cwd(&root, Some(dir))
                        .canonicalize()
                        .is_ok_and(|path| {
                            path == directory
                                || units.iter().any(|unit| {
                                    unit.provider == **id
                                        && unit.root == path
                                        && unit.members.contains(&directory)
                                })
                        })
                })
            })
            .map(|(id, entry)| {
                let mut config = ProviderConfig::try_from(entry)?;
                if let Some(registries) = &mut config.registries {
                    crate::package_sources::validate_override(id, registries)?;
                }
                config.config_sources = config_sources.clone();
                config.project_config = Some(
                    local_path
                        .clone()
                        .unwrap_or_else(|| config_path.to_path_buf()),
                );
                let base = local_path
                    .as_deref()
                    .and_then(Path::parent)
                    .unwrap_or(&root);
                for path in config.sources.iter_mut().chain(&mut config.outputs) {
                    *path = owned_path(base, path);
                }
                config.project_tools = crate::config::dependency_tool_versions(
                    local_path.as_deref().unwrap_or(config_path),
                    local_path.is_none().then_some(root.as_path()),
                )?;
                if entry.dir.is_some() {
                    config.dir = None;
                }
                Ok((id.clone(), config))
            })
            .collect::<Result<_>>()?;
        let workspaces: Vec<&str> = units
            .iter()
            .filter(|unit| unit.members.contains(&directory))
            .map(|unit| unit.provider.as_str())
            .collect();
        let Ownership {
            mut projects,
            ignored_locks,
        } = owned_in(&directory, &configs, &disabled, &workspaces)?;
        for unit in units
            .iter()
            .filter(|unit| unit.root == directory && unit.provider == "pnpm")
        {
            if configs.contains_key("pnpm") && !projects.iter().any(|p| p.provider == "pnpm") {
                projects.push(DetectedProject {
                    provider: "pnpm".into(),
                    ecosystem: Ecosystem::Node,
                    root: directory.clone(),
                    manifest: unit.definition.clone(),
                    native_lock: directory
                        .join("pnpm-lock.yaml")
                        .is_file()
                        .then(|| directory.join("pnpm-lock.yaml")),
                    declared_manager: None,
                });
            }
        }
        for project in projects {
            let matches: Vec<_> = units
                .iter()
                .filter(|unit| {
                    unit.provider == project.provider
                        && (unit.root == directory || unit.members.contains(&directory))
                })
                .collect();
            if matches.len() > 1 {
                return Err(Error::config(
                    "overlapping native workspaces claim the same project",
                ));
            }
            let unit = matches.first().map(|unit| (*unit).clone());
            if project.ecosystem == Ecosystem::Node
                && units
                    .iter()
                    .any(|unit| unit.provider == "pnpm" && unit.members.contains(&directory))
                && project.provider != "pnpm"
            {
                return Err(Error::config(
                    "pnpm workspace member has a conflicting package manager",
                ));
            }
            if let Some(unit) = &unit {
                if unit.root != directory && project.native_lock.is_some() {
                    return Err(Error::config("workspace member has an independent lockfile; remove it or exclude the project from the native workspace"));
                }
            }
            let config = configs.get(&*project.provider).unwrap().clone();
            let choice = select_installer(&project, &[])?;
            let _ = choice; // Validate even when CLI filters omit this project.
            let ignored_locks = ignored_locks
                .iter()
                .filter(|lock| unit.is_some() && lock.ecosystem == project.ecosystem)
                .cloned()
                .collect();
            result.push(ProjectEntry {
                relative: relative.clone(),
                source: source.clone(),
                project,
                config,
                unit,
                ignored_locks,
            });
        }
        for (id, config) in &configs {
            if provider_schema(id).is_none()
                && (directory == root
                    || local_path.is_some()
                    || declarations.iter().any(|d| d.providers.contains_key(id)))
            {
                result.push(ProjectEntry {
                    relative: relative.clone(),
                    source: source.clone(),
                    project: detect_custom(
                        id,
                        &directory,
                        local_path.as_deref().unwrap_or(config_path),
                    ),
                    config: config.clone(),
                    unit: None,
                    ignored_locks: Vec::new(),
                });
            }
        }
    }
    for unit in &units {
        let entries: Vec<_> = result
            .iter()
            .filter(|entry| entry.unit.as_ref() == Some(unit))
            .collect();
        let manager_versions: std::collections::BTreeSet<_> = entries
            .iter()
            .filter_map(|entry| {
                entry
                    .project
                    .declared_manager
                    .as_ref()
                    .and_then(|manager| manager.version.as_deref())
            })
            .collect();
        if manager_versions.len() > 1 {
            return Err(Error::config(
                "shared workspace members declare conflicting package-manager versions",
            ));
        }
        if let Some(first) = entries.first() {
            if entries.iter().any(|entry| {
                let mut left = entry.config.clone();
                let mut right = first.config.clone();
                left.config_sources.clear();
                right.config_sources.clear();
                left.project_config = None;
                right.project_config = None;
                left != right
            }) || entries.len() != unit.members.len() + 1
            {
                return Err(Error::config(format!("{}: shared {} workspace requires identical provider options and enabled members; auto/disable/run/index conflicts cannot be honored by one installation", unit.root.display(), unit.provider)));
            }
        }
    }
    for unit in &units {
        let mut sources: Vec<_> = result
            .iter()
            .filter(|entry| entry.unit.as_ref() == Some(unit))
            .flat_map(|entry| entry.config.config_sources.clone())
            .collect();
        sources.sort();
        sources.dedup();
        for entry in result
            .iter_mut()
            .filter(|entry| entry.unit.as_ref() == Some(unit))
        {
            entry.config.config_sources = sources.clone();
        }
    }
    result.sort_by_key(ProjectEntry::id);
    Ok(result)
}

/// Lock and manifest ownership must be determined using all known providers,
/// including disabled ones. A filter must never hide a contradictory lockfile.
///
/// `workspaces` names the providers of the native workspaces this directory is
/// a member of. The workspace's installation runs at its root and never reads a
/// member's lockfile of another installer (pnpm ignores a member's
/// `package-lock.json`), so such a lockfile does not decide who owns the
/// member: it is set aside and reported instead. A standalone project, and a
/// workspace root itself, keep the strict rule that two lockfiles conflict.
///
/// For the same reason a member with neither a declaration nor a lockfile
/// belongs to its workspace's installer even when other providers of the
/// ecosystem are enabled: a shared workspace requires every member to be owned
/// by that installer, so any other choice would be refused later anyway.
pub fn owned_in(
    directory: &Path,
    configs: &BTreeMap<String, ProviderConfig>,
    disabled: &[String],
    workspaces: &[&str],
) -> Result<Ownership> {
    let mut all = discover(directory, Some(directory), PROVIDERS)?;
    let mut ignored_locks = Vec::new();
    let shared_in = |ecosystem: Ecosystem| {
        workspaces.iter().copied().find(|workspace| {
            provider_schema(workspace).is_some_and(|schema| schema.ecosystem == ecosystem)
        })
    };
    for project in &mut all {
        if shared_in(project.ecosystem).is_some_and(|shared| shared != project.provider) {
            if let Some(path) = project.native_lock.take() {
                ignored_locks.push(IgnoredLock {
                    provider: project.provider.to_string(),
                    ecosystem: project.ecosystem,
                    path,
                });
            }
        }
    }
    let mut result = Vec::new();
    for ecosystem in [
        Ecosystem::Node,
        Ecosystem::Python,
        Ecosystem::Go,
        Ecosystem::Rust,
        Ecosystem::Deno,
    ] {
        let peers: Vec<_> = all.iter().filter(|p| p.ecosystem == ecosystem).collect();
        let locked: Vec<_> = peers.iter().filter(|p| p.native_lock.is_some()).collect();
        if locked.len() > 1 {
            return Err(Error::config(format!(
                "{} has conflicting lockfiles for {}",
                directory.display(),
                locked
                    .iter()
                    .map(|p| &*p.provider)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let declared = peers.iter().find_map(|p| p.declared_manager.as_ref());
        if let (Some(declared), Some(locked)) = (declared, locked.first()) {
            if declared.name != locked.provider {
                return Err(Error::config(format!(
                    "{} declares `{}` but {} is owned by `{}`",
                    directory.display(),
                    owner_for_message(&declared.name, ecosystem, &locked.manifest)?,
                    locked.native_lock.as_ref().unwrap().display(),
                    locked.provider
                )));
            }
        }
        let owner = declared
            .map(|d| d.name.as_str())
            .or_else(|| locked.first().map(|p| &*p.provider));
        if owner.is_some_and(|owner| disabled.iter().any(|id| id == owner)) {
            continue;
        }
        let mut eligible: Vec<_> = peers
            .iter()
            .filter(|p| {
                configs.contains_key(&*p.provider)
                    && owner.is_none_or(|owner| owner == &*p.provider)
            })
            .collect();
        if let Some(shared) = shared_in(ecosystem) {
            if owner.is_none() && eligible.iter().any(|p| p.provider == shared) {
                eligible.retain(|p| p.provider == shared);
            }
        }
        if eligible.is_empty() {
            if let Some(owner) = owner {
                if let Some(rival) = peers
                    .iter()
                    .find(|peer| configs.contains_key(&*peer.provider))
                {
                    let owner = owner_for_message(owner, ecosystem, &rival.manifest)?;
                    return Err(Error::config(format!("{} declares package manager `{owner}`, so provider `{}` does not own it; enable `[deps.{owner}]` instead", directory.display(), rival.provider)));
                }
            }
        }
        if eligible.len() > 1 {
            return Err(Error::config(format!("{} has ambiguous {} providers; declare packageManager, retain one lockfile, or select one provider per project", directory.display(), ecosystem.as_str())));
        }
        if let Some(project) = eligible.first() {
            result.push((***project).clone());
        }
    }
    Ok(Ownership {
        projects: result,
        ignored_locks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_catalog_input_paths_use_the_logical_root() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let bundle = temp.path().join("bundle");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&bundle).unwrap();
        std::fs::write(
            project.join("package.json"),
            r#"{"packageManager":"npm@11.0.0"}"#,
        )
        .unwrap();
        let path = bundle.join("osdk.toml");
        std::fs::write(
            &path,
            "[deps.npm]\nsources=['package.json']\noutputs=['node_modules']\n",
        )
        .unwrap();
        let config = crate::config::inheritance::deps_file(&path, Some(&project)).unwrap();
        let entries = catalog(&project, &path, &config).unwrap();
        assert_eq!(entries.len(), 1);
        let canonical = project.canonicalize().unwrap();
        assert_eq!(
            entries[0].config.sources,
            vec![canonical
                .join("package.json")
                .to_string_lossy()
                .into_owned()]
        );
        assert_eq!(
            entries[0].config.outputs,
            vec![canonical
                .join("node_modules")
                .to_string_lossy()
                .into_owned()]
        );
    }

    fn write(root: &Path, path: &str, contents: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    #[test]
    fn declared_sources_and_outputs_keep_their_file_owner_through_inheritance() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "osdk.toml",
            "[deps]\nroots=['api']\n[deps.npm]\nsources=['shared.txt']\noutputs=['result']\n",
        );
        write(root, "package.json", r#"{"packageManager":"npm@11"}"#);
        write(root, "api/package.json", r#"{"packageManager":"npm@11"}"#);
        write(root, "api/osdk.toml", "extends='../osdk.toml'\n");
        let config = crate::config::inheritance::deps_file(&root.join("osdk.toml"), None).unwrap();
        let entries = catalog(root, &root.join("osdk.toml"), &config).unwrap();
        assert_eq!(entries.len(), 2);
        let root = root.canonicalize().unwrap();
        for entry in entries {
            assert_eq!(
                entry.config.sources,
                [root.join("shared.txt").to_string_lossy().to_string()]
            );
            assert_eq!(
                entry.config.outputs,
                [root.join("result").to_string_lossy().to_string()]
            );
        }
    }

    #[test]
    fn explicit_empty_disable_replaces_the_default_list() {
        let config: DepsConfig =
            toml::from_str("disable=['npm']\n[npm]\n[projects.'api']\ndisable=[]\n").unwrap();
        let declaration = &config.projects["api"];
        assert!(project_providers(&config, &[]).unwrap().is_empty());
        assert!(project_providers(&config, &[declaration])
            .unwrap()
            .contains_key("npm"));
    }

    #[test]
    fn mixed_managers_route_once_without_child_configs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "osdk.toml", "");
        write(
            root,
            "apps/a/package.json",
            r#"{"packageManager":"pnpm@10"}"#,
        );
        write(
            root,
            "apps/b/package.json",
            r#"{"packageManager":"npm@11"}"#,
        );
        write(root, "apps/c/requirements.txt", "idna==3.10");
        write(root, "osdk.toml", "");
        let config: DepsConfig=toml::from_str("roots=['apps/*','apps/a']\n[pnpm]\n[npm]\n[projects.'apps/c'.pip-requirements]\nauto=false\n").unwrap();
        let found = catalog(root, &root.join("osdk.toml"), &config).unwrap();
        assert_eq!(
            found.iter().map(ProjectEntry::id).collect::<Vec<_>>(),
            ["//apps/a:pnpm", "//apps/b:npm", "//apps/c:pip-requirements"]
        );
        assert!(!found[2].config.auto);
        write(root, "apps/a/package-lock.json", "{}");
        assert!(catalog(root, &root.join("osdk.toml"), &config).is_err());
    }
    fn pnpm_workspace_with_npm_locked_member(root: &Path) -> DepsConfig {
        write(root, "osdk.toml", "");
        write(
            root,
            "package.json",
            r#"{"name":"dev-flow","private":true}"#,
        );
        write(
            root,
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'
",
        );
        write(
            root,
            "pnpm-workspace.yaml",
            "packages: ['packages/*']
",
        );
        write(root, "packages/app/package.json", r#"{"name":"app"}"#);
        write(
            root,
            "packages/figma-service/package.json",
            r#"{"name":"figma-service"}"#,
        );
        write(root, "packages/figma-service/package-lock.json", "{}");
        toml::from_str(
            "[pnpm]
",
        )
        .unwrap()
    }

    #[test]
    fn a_workspace_member_lockfile_of_another_installer_does_not_decide_ownership() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = pnpm_workspace_with_npm_locked_member(root);
        let found = catalog(root, &root.join("osdk.toml"), &config).unwrap();
        assert_eq!(
            found.iter().map(ProjectEntry::id).collect::<Vec<_>>(),
            [
                "//:pnpm",
                "//packages/app:pnpm",
                "//packages/figma-service:pnpm"
            ]
        );
        let member = &found[2];
        assert!(member.unit.is_some());
        assert_eq!(member.project.native_lock, None);
        let lock = root
            .canonicalize()
            .unwrap()
            .join("packages/figma-service/package-lock.json");
        assert_eq!(
            member.ignored_locks,
            [IgnoredLock {
                provider: "npm".into(),
                ecosystem: Ecosystem::Node,
                path: lock,
            }]
        );
        assert!(found[0].ignored_locks.is_empty() && found[1].ignored_locks.is_empty());
    }

    #[test]
    fn workspace_lock_exemption_keeps_every_other_conflict_strict() {
        // The member's own declaration still wins over the workspace.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = pnpm_workspace_with_npm_locked_member(root);
        write(
            root,
            "packages/figma-service/package.json",
            r#"{"packageManager":"npm@11.0.0"}"#,
        );
        let error = catalog(root, &root.join("osdk.toml"), &config).unwrap_err();
        assert!(error.to_string().contains("declares package manager `npm`"));

        // A lockfile of the workspace's own installer is still independent.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = pnpm_workspace_with_npm_locked_member(root);
        write(
            root,
            "packages/app/pnpm-lock.yaml",
            "lockfileVersion: '9.0'
",
        );
        let error = catalog(root, &root.join("osdk.toml"), &config).unwrap_err();
        assert!(
            error.to_string().contains("independent lockfile"),
            "{error}"
        );

        // The workspace root itself is not a member: two lockfiles conflict.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = pnpm_workspace_with_npm_locked_member(root);
        write(root, "package-lock.json", "{}");
        let error = catalog(root, &root.join("osdk.toml"), &config).unwrap_err();
        assert!(
            error.to_string().contains("conflicting lockfiles"),
            "{error}"
        );

        // The same directory outside any workspace keeps its npm ownership.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = pnpm_workspace_with_npm_locked_member(root);
        write(
            root,
            "pnpm-workspace.yaml",
            "packages: ['packages/app']
",
        );
        let config = DepsConfig {
            roots: vec!["packages/figma-service".into()],
            ..config
        };
        let error = catalog(root, &root.join("osdk.toml"), &config).unwrap_err();
        assert!(
            error.to_string().contains("enable `[deps.npm]` instead"),
            "{error}"
        );
    }

    #[test]
    fn a_workspace_member_defaults_to_the_workspace_installer_among_enabled_providers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        pnpm_workspace_with_npm_locked_member(root);
        write(root, "tools/deploy/package.json", r#"{"name":"deploy"}"#);
        write(root, "tools/deploy/package-lock.json", "{}");
        let config: DepsConfig = toml::from_str(
            "roots=['tools/deploy']
[pnpm]
[npm]
",
        )
        .unwrap();
        let found = catalog(root, &root.join("osdk.toml"), &config).unwrap();
        assert_eq!(
            found.iter().map(ProjectEntry::id).collect::<Vec<_>>(),
            [
                "//:pnpm",
                "//packages/app:pnpm",
                "//packages/figma-service:pnpm",
                "//tools/deploy:npm"
            ]
        );
        assert_eq!(found[2].ignored_locks.len(), 1);
        assert!(found[3].unit.is_none());

        // Outside a workspace nothing breaks the tie.
        write(root, "tools/plain/package.json", r#"{"name":"plain"}"#);
        let config: DepsConfig = toml::from_str(
            "roots=['tools/plain']
[pnpm]
[npm]
",
        )
        .unwrap();
        let error = catalog(root, &root.join("osdk.toml"), &config).unwrap_err();
        assert!(
            error.to_string().contains("ambiguous node providers"),
            "{error}"
        );

        // A member's own declaration still outranks its workspace.
        let config: DepsConfig = toml::from_str(
            "[pnpm]
[npm]
",
        )
        .unwrap();
        write(
            root,
            "packages/app/package.json",
            r#"{"packageManager":"npm@11.0.0"}"#,
        );
        let error = catalog(root, &root.join("osdk.toml"), &config).unwrap_err();
        assert!(
            error.to_string().contains("conflicting package manager"),
            "{error}"
        );
    }

    #[test]
    fn overrides_keep_false_and_empty_and_merge_env() {
        let config: DepsConfig=toml::from_str("[uv]\nenv={A='1',B='1'}\n[projects.'api'.uv]\nauto=false\nsources=[]\noutputs=[]\nenv={B='2'}\n").unwrap();
        let entries = project_providers(&config, &[&config.projects["api"]]).unwrap();
        let cfg = ProviderConfig::try_from(&entries["uv"]).unwrap();
        assert!(!cfg.auto);
        assert!(cfg.sources_explicit);
        assert!(cfg.outputs_explicit);
        assert_eq!(cfg.env["A"], "1");
        assert_eq!(cfg.env["B"], "2");
    }
}
