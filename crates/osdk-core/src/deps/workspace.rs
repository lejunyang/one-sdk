//! Native workspace membership, shared installations and lockfile ownership.
use super::DetectedProject;
use crate::error::{Error, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub(super) const CARGO_PROGRAM_CANDIDATES: [&str; 2] = ["cargo.exe", "cargo"];
pub const CARGO_LOCKFILE_ENV: &str = "CARGO_RESOLVER_LOCKFILE_PATH";
const CARGO_WORKSPACE_QUERY: &[&str] = &[
    "metadata",
    "--no-deps",
    "--format-version",
    "1",
    "--offline",
];

pub struct NativeLockOwner {
    pub root: PathBuf,
    pub lock: Option<PathBuf>,
    /// Absolute paths relevant to freshness when a lock belongs to a workspace.
    pub inputs: Vec<PathBuf>,
    /// Cargo can validate a locked fetch even when metadata cannot prove freshness.
    pub inputs_complete: bool,
    pub status: NativeLockStatus,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeLockStatus {
    /// The native lock lookup has a conclusive result.
    Checked,
    /// The configured tool is not available for a read-only query yet.
    CargoUnavailable,
    /// The query did not establish Cargo workspace membership.
    CargoWorkspaceUnknown,
    /// Cargo confirmed membership, but the effective lock path is unresolved.
    CargoLockPathUnknown,
}

pub struct NativeLockQuery {
    pub output: std::process::Output,
    pub cargo_home: Option<PathBuf>,
    pub cargo_lockfile_override: Option<PathBuf>,
}

/// A read-only native query using a tool that is already available.
pub trait NativeLockProbe {
    fn query(
        &self,
        program_candidates: &[String],
        args: &[&str],
        cwd: &Path,
    ) -> std::io::Result<Option<NativeLockQuery>>;
}

#[derive(serde::Deserialize)]
struct CargoMetadata {
    workspace_root: PathBuf,
    packages: Vec<CargoPackage>,
}

#[derive(serde::Deserialize)]
struct CargoPackage {
    manifest_path: PathBuf,
    dependencies: Vec<CargoDependency>,
}

#[derive(serde::Deserialize)]
struct CargoDependency {
    path: Option<PathBuf>,
}

pub fn native_lock_owner(
    project: &DetectedProject,
    cwd: &Path,
    ceiling: Option<&Path>,
    probe: &dyn NativeLockProbe,
) -> Result<NativeLockOwner> {
    let mut owner = NativeLockOwner {
        root: project.root.clone(),
        lock: project.native_lock.clone(),
        inputs: Vec::new(),
        inputs_complete: true,
        status: NativeLockStatus::Checked,
        reason: None,
    };
    match &*project.provider {
        // npm decides the effective lock from the `workspaces` declaration of a
        // parent manifest; that is a static filesystem question, so it is
        // answered without starting the package manager (previews and
        // `--no-install-tools` must see the same answer).
        "npm" => return npm_lock_owner(project, ceiling),
        "cargo" => {}
        _ => return Ok(owner),
    }
    // Cargo alone decides whether the lock beside the selected manifest is used.
    owner.lock = None;
    owner.inputs_complete = false;
    owner.status = NativeLockStatus::CargoWorkspaceUnknown;

    let candidates = CARGO_PROGRAM_CANDIDATES.map(str::to_owned);
    let query = match probe.query(&candidates, CARGO_WORKSPACE_QUERY, cwd) {
        Ok(Some(query)) if query.output.status.success() => Ok(query),
        Ok(Some(query)) => {
            let stderr = String::from_utf8_lossy(&query.output.stderr);
            let first_line = stderr.lines().find(|line| !line.trim().is_empty());
            Err(match first_line {
                Some(line) => format!(
                    "Cargo could not determine workspace membership: {}",
                    crate::package_sources::display_value(line.trim())
                ),
                None => format!(
                    "Cargo could not determine workspace membership ({})",
                    query.output.status
                ),
            })
        }
        Ok(None) => {
            owner.status = NativeLockStatus::CargoUnavailable;
            Err("cannot determine Cargo workspace membership without an installed or linked Cargo; run `osdk install rust`".into())
        }
        Err(error) => Err(format!("cannot query Cargo workspace membership: {error}")),
    };
    let result = query.and_then(|query| {
        owner
            .apply_cargo_metadata(project, cwd, query, probe)
            .map_err(|error| format!("cannot use Cargo workspace metadata: {error}"))
    });
    if let Err(reason) = result {
        owner.reason = Some(reason);
    }
    Ok(owner)
}

impl NativeLockOwner {
    fn apply_cargo_metadata(
        &mut self,
        project: &DetectedProject,
        cwd: &Path,
        query: NativeLockQuery,
        probe: &dyn NativeLockProbe,
    ) -> Result<()> {
        let metadata: CargoMetadata = serde_json::from_slice(&query.output.stdout)
            .map_err(|_| Error::config("Cargo returned invalid workspace metadata"))?;
        let canonicalize = |path: &Path| dunce::canonicalize(path).map_err(|e| Error::io(path, e));
        let root = canonicalize(&metadata.workspace_root)?;
        let manifests = metadata
            .packages
            .iter()
            .map(|package| canonicalize(&package.manifest_path))
            .collect::<Result<Vec<_>>>()?;
        let is_root = root == canonicalize(cwd)?;
        // With an explicit deps.dir Cargo finds the manifest from that cwd.
        // Otherwise require Cargo's answer to include the selected package.
        if !is_root && cwd == project.root && !manifests.contains(&canonicalize(&project.manifest)?)
        {
            self.reason = Some(
                "Cargo metadata does not list the selected manifest as a workspace member".into(),
            );
            return Ok(());
        }

        self.root.clone_from(&root);
        self.status = NativeLockStatus::Checked;
        let (config, configured) = match cargo_lock_configuration(cwd, &query, probe) {
            Ok(configuration) => configuration,
            Err(error) => {
                self.status = NativeLockStatus::CargoLockPathUnknown;
                self.reason = Some(format!(
                    "cannot establish the effective Cargo lockfile: {error}"
                ));
                return Ok(());
            }
        };
        let lock = configured
            .clone()
            .unwrap_or_else(|| root.join("Cargo.lock"));
        let root_manifest = root.join("Cargo.toml");
        // --no-deps can describe direct path dependencies of every member,
        // but cannot see the dependency graph behind nonmembers or overrides.
        self.inputs_complete = !config.local_overrides
            && read_cargo_toml(&root_manifest).is_ok_and(|manifest| {
                !["patch", "replace"]
                    .iter()
                    .any(|key| manifest.contains_key(*key))
            })
            && metadata
                .packages
                .iter()
                .flat_map(|package| &package.dependencies)
                .all(|dependency| {
                    dependency.path.as_ref().is_none_or(|path| {
                        dunce::canonicalize(path.join("Cargo.toml"))
                            .is_ok_and(|path| manifests.contains(&path))
                    })
                });
        self.inputs = manifests;
        self.inputs.extend([root_manifest, lock.clone()]);
        self.inputs.extend(config.files);
        if lock.is_file() {
            self.lock = Some(lock);
        } else if configured.is_some() {
            self.reason = Some(format!(
                "configured Cargo lockfile {} is missing",
                lock.display()
            ));
        } else if is_root {
            self.reason = Some(format!(
                "no Cargo.lock in {}; Cargo uses this directory as its workspace root",
                root.display()
            ));
        } else {
            self.reason = Some(format!(
                "no Cargo.lock in Cargo workspace root {}",
                root.display()
            ));
        }
        Ok(())
    }
}

/// Resolve the npm lock that governs the selected project.
///
/// A member without a local lock uses the lockfile of the nearest ancestor
/// whose `package.json` lists it under `workspaces`. That decision is static:
/// it reads manifests and globs, so a `--dry-run` and a `--no-install-tools`
/// run reach the same conclusion as a real install. Only *which lock is
/// effective* is decided here; the member's manifest, working directory and
/// installation scope stay the member's own.
///
/// The search never climbs above `ceiling` (the directory holding the
/// `osdk.toml` that configured deps). With no ceiling there is no upward
/// search, because a lock borrowed from an undeclared ancestor would be a
/// guess.
pub fn npm_lock_owner(
    project: &DetectedProject,
    ceiling: Option<&Path>,
) -> Result<NativeLockOwner> {
    let mut owner = NativeLockOwner {
        root: project.root.clone(),
        lock: project.native_lock.clone(),
        inputs: Vec::new(),
        inputs_complete: true,
        status: NativeLockStatus::Checked,
        reason: None,
    };
    // A local npm file establishes ownership even if empty. Never borrow
    // another project's lock to cover an incomplete local one.
    let root = if project.native_lock.is_some() {
        project.root.clone()
    } else if let Some(root) = declaring_npm_workspace_root(&project.root, ceiling)? {
        root
    } else {
        // Not a declared member of any configured workspace: the project is
        // independent, and an ancestor lock must not be borrowed.
        return Ok(owner);
    };
    owner.root.clone_from(&root);
    owner.inputs.push(root.join("package.json"));
    owner.lock = npm_workspace_lock(&root);
    match &owner.lock {
        Some(lock) => owner.inputs.push(lock.clone()),
        None if owner.root == project.root => {
            owner.reason = Some(format!("empty npm lockfile in {}", root.display()))
        }
        None => {
            owner.reason = Some(format!(
                "no package-lock.json in npm workspace root {}",
                root.display()
            ))
        }
    }
    Ok(owner)
}

/// The nearest ancestor that lists `project` under its `workspaces`.
///
/// Nearest wins and the walk stops at the first match, so a nested workspace
/// cannot be overridden by an outer one. A manifest that exists but cannot be
/// parsed is an error rather than "not a workspace": skipping it would silently
/// attach the member to a grandparent lock.
pub fn declaring_npm_workspace_root(
    project: &Path,
    ceiling: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let Some(ceiling) = ceiling else {
        return Ok(None);
    };
    // A ceiling outside the member's ancestry would make the walk leave the
    // configured tree; refuse to search rather than borrow from a stranger.
    if !project.starts_with(ceiling) {
        return Ok(None);
    }
    for ancestor in project.ancestors().skip(1) {
        if !ancestor.starts_with(ceiling) {
            break;
        }
        if npm_members(ancestor)?
            .iter()
            .any(|member| member == project)
        {
            return Ok(Some(ancestor.to_path_buf()));
        }
    }
    Ok(None)
}

/// The same bounded expansion for ownership and install-scope checks.
pub fn npm_members(root: &Path) -> Result<Vec<PathBuf>> {
    let manifest = root.join("package.json");
    if !manifest.is_file() {
        return Ok(Vec::new());
    }
    let Some(patterns) = read_npm_workspaces(&manifest)? else {
        return Ok(Vec::new());
    };
    npm_workspace_members(root, &patterns, "package.json")
}

/// Expand npm `workspaces` patterns the way npm's own `@npmcli/map-workspaces`
/// does: first fold the list into final include and exclude pattern sets
/// ([`npm_workspace_patterns`]), then glob the includes while pruning the
/// excludes.
///
/// Evaluating the list as a directory-level add/remove pass instead gets
/// `['packages/*', '!packages/b', 'packages/?']` wrong: npm keeps `b` excluded
/// because the re-including pattern `packages/?` is a *string* that does not
/// match the exclusion glob `packages/b`, while a directory-wise pass would see
/// that `packages/b` matches `packages/?` and re-add it. pnpm and uv use the set
/// form ([`expand_members`]); npm deliberately does not.
fn npm_workspace_members(root: &Path, patterns: &[String], manifest: &str) -> Result<Vec<PathBuf>> {
    let (includes, excludes) = npm_workspace_patterns(patterns)?;
    let mut selected: Vec<PathBuf> = Vec::new();
    for pattern in &includes {
        selected.extend(expand_pattern(root, pattern, &excludes, manifest)?);
    }
    selected.sort();
    selected.dedup();
    Ok(selected)
}

/// Split npm `workspaces` patterns into the include and exclude sets npm would
/// glob with.
///
/// This mirrors `appendNegatedPatterns` in `@npmcli/map-workspaces`: an odd
/// number of leading `!` marks an exclusion, and a later include pattern
/// revokes an earlier exclusion only when the include *string* matches the
/// exclusion glob. Surviving exclusions then drop include patterns they match,
/// so those are never crawled. Order matters, which is why this cannot be
/// flattened into one include set and one exclude set.
fn npm_workspace_patterns(patterns: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    let mut includes: Vec<String> = Vec::new();
    let mut excludes: Vec<String> = Vec::new();
    for raw in patterns {
        let bangs = raw.chars().take_while(|c| *c == '!').count();
        let rest = &raw[bangs..];
        // npm strips one optional `.` then any leading slashes: `./foo` and
        // `//foo` both become `foo`.
        let pattern = match rest.strip_prefix("./") {
            Some(stripped) => stripped.trim_start_matches('/'),
            None => rest.trim_start_matches('/'),
        }
        .to_string();
        if bangs % 2 == 1 {
            excludes.push(pattern);
            continue;
        }
        // A later include revokes earlier exclusions whose glob matches the
        // include pattern as a plain string. npm removes at most one match per
        // include because it splices inside a forward loop without stepping
        // back, so replicate that instead of "fixing" it.
        let mut index = 0;
        while index < excludes.len() {
            if matcher(&excludes[index])?.is_match(&pattern) {
                excludes.remove(index);
            }
            index += 1;
        }
        includes.push(pattern);
    }
    for exclude in &excludes {
        let glob = matcher(exclude)?;
        includes.retain(|include| !glob.is_match(include));
    }
    Ok((includes, excludes))
}

/// Expand one workspace include pattern into canonical member directories,
/// pruning any directory that matches an exclusion pattern.
fn expand_pattern(
    root: &Path,
    pattern: &str,
    excludes: &[String],
    manifest: &str,
) -> Result<Vec<PathBuf>> {
    matcher(pattern)?; // Validate before touching any directory.
    let exclude = excludes
        .iter()
        .map(|p| matcher(p))
        .collect::<Result<Vec<_>>>()?;
    let parts: Vec<_> = pattern.split('/').filter(|p| !p.is_empty()).collect();
    if parts.first() == Some(&"**") {
        return Err(Error::config(
            "workspace `**` requires a bounded directory prefix, such as packages/**",
        ));
    }
    let mut result = Vec::new();
    expand(root, root, &parts, &exclude, &mut result)?;
    let mut result = result
        .into_iter()
        .map(|path| path.canonicalize().map_err(|e| Error::io(&path, e)))
        .collect::<Result<Vec<_>>>()?;
    result.sort();
    result.dedup();
    result.retain(|path| path != root && path.join(manifest).is_file());
    Ok(result)
}

/// Read the `workspaces` field from a `package.json`.
///
/// npm accepts a bare array or an object with a `packages` array; anything else
/// is malformed and reported instead of being treated as "no workspaces".
/// Patterns are returned in declared order, `!` prefixes intact, because order
/// is meaningful to npm (see [`npm_workspace_members`]).
fn read_npm_workspaces(manifest: &Path) -> Result<Option<Vec<String>>> {
    let text = std::fs::read_to_string(manifest).map_err(|error| Error::io(manifest, error))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::config(format!("{}: {error}", manifest.display())))?;
    let Some(workspaces) = value.get("workspaces") else {
        return Ok(None);
    };
    let packages = match workspaces {
        serde_json::Value::Array(_) => workspaces,
        serde_json::Value::Object(object) => object.get("packages").ok_or_else(|| {
            Error::config(format!(
                "{}: workspaces.packages must be a list",
                manifest.display()
            ))
        })?,
        _ => {
            return Err(Error::config(format!(
                "{}: workspaces must be a list or an object with `packages`",
                manifest.display()
            )))
        }
    };
    let patterns = packages.as_array().ok_or_else(|| {
        Error::config(format!(
            "{}: workspaces.packages must be a list",
            manifest.display()
        ))
    })?;
    let mut patterns_out = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let pattern = pattern.as_str().ok_or_else(|| {
            Error::config(format!(
                "{}: workspace patterns must be strings",
                manifest.display()
            ))
        })?;
        patterns_out.push(pattern.to_string());
    }
    Ok(Some(patterns_out))
}

/// Arborist loads `shrinkwrap || packageLock` before parsing JSON. A zero-byte
/// file falls through, but even one space is input for npm to validate.
fn npm_workspace_lock(root: &Path) -> Option<PathBuf> {
    let schema = super::provider_schema("npm")?;
    schema
        .native_locks
        .iter()
        .map(|name| root.join(name))
        .find(|path| {
            path.metadata()
                .is_ok_and(|file| file.is_file() && file.len() != 0)
        })
}

fn cargo_lock_configuration(
    cwd: &Path,
    query: &NativeLockQuery,
    probe: &dyn NativeLockProbe,
) -> Result<(CargoConfigInputs, Option<PathBuf>)> {
    let cargo_home = query.cargo_home.as_deref().ok_or_else(|| {
        Error::config("the fetch environment leaves Cargo's home to the operating system")
    })?;
    let mut config = CargoConfigInputs::load(cwd, cargo_home)?;
    let override_path = query
        .cargo_lockfile_override
        .as_ref()
        .map(|path| cwd.join(path))
        .or_else(|| config.lockfile.take());
    let configured = match override_path {
        Some(path) if cargo_supports_lockfile_override(cwd, probe)? => {
            // Cargo opens Cargo.lock in the configured path's parent directory.
            // Rebuild the filename so a trailing separator has the same meaning.
            let directory = path.parent().ok_or_else(|| {
                Error::config("configured Cargo lockfile has no parent directory")
            })?;
            Some(directory.join("Cargo.lock"))
        }
        _ => None,
    };
    Ok((config, configured))
}

fn cargo_supports_lockfile_override(cwd: &Path, probe: &dyn NativeLockProbe) -> Result<bool> {
    let candidates = CARGO_PROGRAM_CANDIDATES.map(str::to_owned);
    let version = probe
        .query(&candidates, &["--version"], cwd)
        .map_err(|error| Error::io(cwd, error))?
        .filter(|query| query.output.status.success())
        .and_then(|query| {
            String::from_utf8_lossy(&query.output.stdout)
                .split_whitespace()
                .nth(1)
                .and_then(|version| semver::Version::parse(version).ok())
        })
        .ok_or_else(|| Error::config("could not determine Cargo lockfile-path support"))?;
    Ok((version.major, version.minor) >= (1, 97))
}

#[derive(Default)]
struct CargoConfigInputs {
    lockfile: Option<PathBuf>,
    files: Vec<PathBuf>,
    local_overrides: bool,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum CargoConfigInclude {
    Path(PathBuf),
    Table { path: PathBuf },
}

impl CargoConfigInputs {
    fn load(cwd: &Path, cargo_home: &Path) -> Result<Self> {
        // Stack order mirrors Cargo's scalar precedence: cwd before parents,
        // then CARGO_HOME. The extensionless filename wins at each location.
        let home_id = cargo_config_directory_id(cargo_home)?;
        let mut home_seen = false;
        let mut pending = Vec::new();
        for dir in cwd.ancestors().map(|dir| dir.join(".cargo")) {
            home_seen |= cargo_config_directory_id(&dir)? == home_id;
            pending.extend(cargo_config_file(&dir));
        }
        // Keep the ancestor spelling for relative includes. Cargo skips the
        // home-level lookup when an ancestor already visited that directory.
        if !home_seen {
            pending.extend(cargo_config_file(cargo_home));
        }
        pending.reverse();
        let mut visited = HashSet::new();
        let mut result = Self::default();
        while let Some(path) = pending.pop() {
            // Cargo already validated the include graph during metadata.
            if !path.is_file() || !visited.insert(path.clone()) {
                continue;
            }
            let config = read_cargo_toml(&path)?;
            let directory = path.parent().unwrap();
            if result.lockfile.is_none() {
                result.lockfile = config
                    .get("resolver")
                    .and_then(|resolver| resolver.get("lockfile-path"))
                    .and_then(toml::Value::as_str)
                    .map(|lockfile| directory.parent().unwrap_or(directory).join(lockfile));
            }
            result.local_overrides |= ["patch", "paths", "source"]
                .iter()
                .any(|key| config.contains_key(*key));
            if let Some(include) = config.get("include") {
                let includes: Vec<CargoConfigInclude> = include
                    .clone()
                    .try_into()
                    .map_err(|error| Error::config(format!("{}: {error}", path.display())))?;
                // Later includes take precedence over earlier ones, below
                // the file that includes them.
                pending.extend(includes.into_iter().map(|include| {
                    let include = match include {
                        CargoConfigInclude::Path(path) | CargoConfigInclude::Table { path } => path,
                    };
                    // Cargo normalizes the include before interpreting any
                    // relative paths defined by that file.
                    crate::fs::normalize_lexically(&directory.join(include))
                }));
            }
            result.files.push(path);
        }
        Ok(result)
    }
}

fn cargo_config_directory_id(path: &Path) -> Result<PathBuf> {
    match dunce::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(Error::io(path, error)),
    }
}

fn cargo_config_file(directory: &Path) -> Option<PathBuf> {
    ["config", "config.toml"]
        .map(|name| directory.join(name))
        .into_iter()
        .find(|path| path.is_file())
}

fn read_cargo_toml(path: &Path) -> Result<toml::Table> {
    let text = std::fs::read_to_string(path).map_err(|error| Error::io(path, error))?;
    toml::from_str(&text)
        .map_err(|error| Error::config(format!("{}: {}", path.display(), error.message())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceUnit {
    pub root: PathBuf,
    pub provider: String,
    pub definition: PathBuf,
    pub members: Vec<PathBuf>,
}
impl WorkspaceUnit {
    pub fn sources(&self) -> Vec<PathBuf> {
        let manifest = if self.provider == "uv" {
            "pyproject.toml"
        } else {
            "package.json"
        };
        let lock = if self.provider == "uv" {
            "uv.lock"
        } else {
            "pnpm-lock.yaml"
        };
        let mut paths = vec![
            self.definition.clone(),
            self.root.join(manifest),
            self.root.join(lock),
        ];
        paths.extend(self.members.iter().map(|member| member.join(manifest)));
        paths.sort();
        paths.dedup();
        paths
    }
    pub fn coverage(&self) -> Vec<String> {
        std::iter::once(&self.root)
            .chain(&self.members)
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect()
    }
}

pub fn detect(root: &Path) -> Result<Vec<WorkspaceUnit>> {
    let canonical = root
        .canonicalize()
        .map_err(|error| Error::io(root, error))?;
    let root = canonical.as_path();
    let mut result = Vec::new();
    let pnpm = root.join("pnpm-workspace.yaml");
    if pnpm.is_file() {
        let text = std::fs::read_to_string(&pnpm).map_err(|e| Error::io(&pnpm, e))?;
        let value: serde_yaml::Value = serde_yaml::from_str(&text)
            .map_err(|e| Error::config(format!("{}: {e}", pnpm.display())))?;
        let patterns = yaml_strings(value.get("packages"), &pnpm)?;
        let (exclude, include): (Vec<_>, Vec<_>) =
            patterns.into_iter().partition(|p| p.starts_with('!'));
        let exclude: Vec<_> = exclude.into_iter().map(|p| p[1..].to_string()).collect();
        result.push(WorkspaceUnit {
            root: root.into(),
            provider: "pnpm".into(),
            definition: pnpm,
            members: expand_members(root, &include, &exclude, "package.json")?,
        });
    }
    let pyproject = root.join("pyproject.toml");
    if pyproject.is_file() {
        let text = std::fs::read_to_string(&pyproject).map_err(|e| Error::io(&pyproject, e))?;
        let value: toml::Value = toml::from_str(&text)
            .map_err(|e| Error::config(format!("{}: {}", pyproject.display(), e.message())))?;
        if let Some(workspace) = value
            .get("tool")
            .and_then(|v| v.get("uv"))
            .and_then(|v| v.get("workspace"))
        {
            let include = toml_strings(workspace.get("members"), &pyproject)?;
            let exclude = toml_strings(workspace.get("exclude"), &pyproject)?;
            result.push(WorkspaceUnit {
                root: root.into(),
                provider: "uv".into(),
                definition: pyproject,
                members: expand_members(root, &include, &exclude, "pyproject.toml")?,
            });
        }
    }
    Ok(result)
}
fn yaml_strings(value: Option<&serde_yaml::Value>, path: &Path) -> Result<Vec<String>> {
    match value {
        None => Ok(Vec::new()),
        Some(value) => value
            .as_sequence()
            .ok_or_else(|| Error::config(format!("{}: packages must be a list", path.display())))?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Error::config("workspace patterns must be strings"))
            })
            .collect(),
    }
}
fn toml_strings(value: Option<&toml::Value>, path: &Path) -> Result<Vec<String>> {
    match value {
        None => Ok(Vec::new()),
        Some(value) => value
            .as_array()
            .ok_or_else(|| {
                Error::config(format!(
                    "{}: workspace patterns must be lists",
                    path.display()
                ))
            })?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Error::config("workspace patterns must be strings"))
            })
            .collect(),
    }
}
fn matcher(pattern: &str) -> Result<globset::GlobMatcher> {
    if Path::new(pattern).is_absolute()
        || pattern.contains(['\\', ':'])
        || pattern.split('/').any(|p| p == "..")
    {
        return Err(Error::config(format!(
            "workspace pattern must remain inside its root: {pattern}"
        )));
    }
    globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| Error::config(e.to_string()))
}

fn expand_members(
    root: &Path,
    includes: &[String],
    excludes: &[String],
    manifest: &str,
) -> Result<Vec<PathBuf>> {
    let exclude = excludes
        .iter()
        .map(|p| matcher(p))
        .collect::<Result<Vec<_>>>()?;
    let mut result = Vec::new();
    for pattern in includes {
        matcher(pattern)?; // Validate before touching any directory.
        let parts: Vec<_> = pattern
            .trim_start_matches("./")
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        if parts.first() == Some(&"**") {
            return Err(Error::config(
                "workspace `**` requires a bounded directory prefix, such as packages/**",
            ));
        }
        expand(root, root, &parts, &exclude, &mut result)?;
    }
    result = result
        .into_iter()
        .map(|path| path.canonicalize().map_err(|e| Error::io(&path, e)))
        .collect::<Result<_>>()?;
    result.sort();
    result.dedup();
    result.retain(|path| path != root && path.join(manifest).is_file());
    Ok(result)
}
fn expand(
    root: &Path,
    directory: &Path,
    parts: &[&str],
    excludes: &[globset::GlobMatcher],
    result: &mut Vec<PathBuf>,
) -> Result<()> {
    let relative = directory
        .strip_prefix(root)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    if excludes.iter().any(|g| g.is_match(&relative)) {
        return Ok(());
    }
    let Some((first, rest)) = parts.split_first() else {
        result.push(directory.into());
        return Ok(());
    };
    if *first == "**" {
        expand(root, directory, rest, excludes, result)?;
    }
    if !first.contains(['*', '?', '[', '{']) {
        let next = directory.join(first);
        if next.is_dir() {
            check_boundary(root, &next)?;
            expand(root, &next, rest, excludes, result)?;
        }
        return Ok(());
    }
    let glob = matcher(first)?;
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io(directory, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(directory, e))?;
        let kind = entry.file_type().map_err(|e| Error::io(entry.path(), e))?;
        if !kind.is_dir() {
            continue;
        } // Never traverse symlinks.
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if ["node_modules", ".venv", ".git", "target"].contains(&&*name) {
            continue;
        }
        if *first == "**" || glob.is_match(&*name) {
            check_boundary(root, &entry.path())?;
            expand(
                root,
                &entry.path(),
                if *first == "**" { parts } else { rest },
                excludes,
                result,
            )?;
        }
    }
    Ok(())
}
fn check_boundary(root: &Path, directory: &Path) -> Result<()> {
    let canonical = directory
        .canonicalize()
        .map_err(|e| Error::io(directory, e))?;
    if !canonical.starts_with(root) {
        return Err(Error::config("workspace member escapes its root"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CargoProbe {
        metadata: serde_json::Value,
        cargo_home: Option<PathBuf>,
    }

    impl NativeLockProbe for CargoProbe {
        fn query(
            &self,
            candidates: &[String],
            args: &[&str],
            cwd: &Path,
        ) -> std::io::Result<Option<NativeLockQuery>> {
            assert!(candidates.iter().any(|name| name == "cargo"));
            assert_eq!(
                args,
                [
                    "metadata",
                    "--no-deps",
                    "--format-version",
                    "1",
                    "--offline"
                ]
            );
            assert!(cwd.join("Cargo.toml").is_file());
            Ok(Some(NativeLockQuery {
                output: std::process::Output {
                    status: std::process::ExitStatus::default(),
                    stdout: serde_json::to_vec(&self.metadata).unwrap(),
                    stderr: Vec::new(),
                },
                cargo_home: self.cargo_home.clone(),
                cargo_lockfile_override: None,
            }))
        }
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn cargo_metadata_binds_the_root_lock_to_listed_members() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(temp.path()).unwrap();
        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "demo/Cargo.toml",
            "other/Cargo.toml",
        ] {
            write(&root, file, "");
        }
        let member = DetectedProject {
            provider: "cargo".into(),
            ecosystem: super::super::Ecosystem::Rust,
            root: root.join("demo"),
            manifest: root.join("demo/Cargo.toml"),
            native_lock: None,
            declared_manager: None,
        };
        let other = root.join("other/Cargo.toml");
        let probe = |manifests: &[&Path]| CargoProbe {
            metadata: serde_json::json!({
                "workspace_root": root,
                "packages": manifests.iter().map(|path| serde_json::json!({"manifest_path": path, "dependencies": []})).collect::<Vec<_>>(),
            }),
            cargo_home: Some(root.join("cargo-home")),
        };
        let owner = native_lock_owner(
            &member,
            &member.root,
            None,
            &probe(&[&member.manifest, &other]),
        )
        .unwrap();
        let lock = root.join("Cargo.lock");
        assert_eq!(owner.root, root);
        assert_eq!(owner.lock.as_ref(), Some(&lock));
        assert_eq!(
            owner.inputs,
            [
                member.manifest.clone(),
                other.clone(),
                root.join("Cargo.toml"),
                lock
            ]
        );
        assert!(owner.reason.is_none());
        assert!(owner.inputs_complete);
        assert_eq!(owner.status, NativeLockStatus::Checked);

        let mut unknown_home = probe(&[&member.manifest, &other]);
        unknown_home.cargo_home = None;
        let owner = native_lock_owner(&member, &member.root, None, &unknown_home).unwrap();
        assert_eq!(owner.root, root);
        assert!(owner.lock.is_none());
        assert!(!owner.inputs_complete);
        assert_eq!(owner.status, NativeLockStatus::CargoLockPathUnknown);

        let owner = native_lock_owner(&member, &member.root, None, &probe(&[&other])).unwrap();
        assert!(owner.lock.is_none());
        assert!(owner.inputs.is_empty());
        assert_eq!(owner.status, NativeLockStatus::CargoWorkspaceUnknown);
        assert!(owner
            .reason
            .unwrap()
            .contains("does not list the selected manifest"));
    }

    #[test]
    fn native_members_exclusions_and_changes_are_freshness_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let canonical_root = tmp.path().canonicalize().unwrap();
        let root = canonical_root.as_path();
        write(
            root,
            "pnpm-workspace.yaml",
            "packages: ['packages/*', '!packages/excluded']\n",
        );
        for member in ["a", "b", "excluded"] {
            write(root, &format!("packages/{member}/package.json"), "{}");
        }
        write(root, "unrelated/package.json", "{}");
        let first = detect(root).unwrap().remove(0);
        assert_eq!(first.members.len(), 2);
        let existing: Vec<_> = first
            .sources()
            .into_iter()
            .filter(|p| p.is_file())
            .collect();
        let hash = crate::deps::state::input_hash(&existing, "plan").unwrap();
        write(
            root,
            "packages/a/package.json",
            r#"{"dependencies":{"is-number":"7.0.0"}}"#,
        );
        assert_ne!(
            hash,
            crate::deps::state::input_hash(&existing, "plan").unwrap()
        );
        write(root, "packages/c/package.json", "{}");
        assert_eq!(detect(root).unwrap()[0].members.len(), 3);
        std::fs::remove_dir_all(root.join("packages/b")).unwrap();
        assert_eq!(detect(root).unwrap()[0].members.len(), 2);
        write(
            root,
            "pyproject.toml",
            "[tool.uv.workspace]\nmembers=['python/*']\nexclude=['python/excluded']",
        );
        write(
            root,
            "python/a/pyproject.toml",
            "[project]\nname='a'\nversion='0.1.0'",
        );
        write(root, "python/excluded/pyproject.toml", "invalid");
        assert_eq!(detect(root).unwrap()[1].members, [root.join("python/a")]);
    }

    fn npm_member(root: &Path, relative: &str) -> DetectedProject {
        let directory = root.join(relative).canonicalize().unwrap();
        DetectedProject {
            provider: "npm".into(),
            ecosystem: super::super::Ecosystem::Node,
            root: directory.clone(),
            manifest: directory.join("package.json"),
            native_lock: None,
            declared_manager: None,
        }
    }

    #[test]
    fn npm_member_uses_the_declared_workspace_root_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "package.json", r#"{"workspaces":["workspaces/*"]}"#);
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        write(
            &root,
            "workspaces/config/package.json",
            r#"{"name":"config"}"#,
        );

        let member = npm_member(&root, "workspaces/config");
        let owner = npm_lock_owner(&member, Some(&root)).unwrap();
        let lock = root.join("package-lock.json");
        assert_eq!(owner.root, root);
        assert_eq!(owner.lock.as_ref(), Some(&lock));
        assert_eq!(owner.inputs, [root.join("package.json"), lock]);
        assert!(owner.inputs_complete);
        assert_eq!(owner.status, NativeLockStatus::Checked);
        assert!(owner.reason.is_none());
    }

    #[test]
    fn npm_member_without_a_root_lock_reports_the_searched_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "package.json", r#"{"workspaces":["workspaces/*"]}"#);
        write(&root, "workspaces/config/package.json", "{}");

        let member = npm_member(&root, "workspaces/config");
        let owner = npm_lock_owner(&member, Some(&root)).unwrap();
        assert_eq!(owner.root, root);
        assert!(owner.lock.is_none());
        assert_eq!(owner.inputs, [root.join("package.json")]);
        let reason = owner
            .reason
            .expect("a declared member must explain the gap");
        assert!(
            reason.contains("no package-lock.json in npm workspace root"),
            "{reason}"
        );
    }

    #[test]
    fn npm_undeclared_child_does_not_borrow_an_ancestor_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "package.json", r#"{"workspaces":["workspaces/*"]}"#);
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        write(&root, "tools/deploy/package.json", "{}");

        let member = npm_member(&root, "tools/deploy");
        let owner = npm_lock_owner(&member, Some(&root)).unwrap();
        assert_eq!(owner.root, member.root);
        assert!(owner.lock.is_none());
        assert!(owner.inputs.is_empty());
        assert!(owner.reason.is_none());
    }

    #[test]
    fn npm_member_keeps_its_own_lock_over_the_workspace_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "package.json", r#"{"workspaces":["workspaces/*"]}"#);
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        write(&root, "workspaces/config/package.json", "{}");
        write(
            &root,
            "workspaces/config/package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );

        let mut member = npm_member(&root, "workspaces/config");
        member.native_lock = Some(member.root.join("package-lock.json"));
        let owner = npm_lock_owner(&member, Some(&root)).unwrap();
        assert_eq!(owner.root, member.root);
        assert_eq!(owner.lock, member.native_lock);
        assert_eq!(
            owner.inputs,
            [member.manifest.clone(), member.native_lock.clone().unwrap()]
        );
    }

    #[test]
    fn npm_workspaces_object_and_exclusions_are_honored() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "package.json",
            r#"{"workspaces":{"packages":["packages/*","!packages/excluded"]}}"#,
        );
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        for member in ["a", "excluded"] {
            write(&root, &format!("packages/{member}/package.json"), "{}");
        }

        let included = npm_lock_owner(&npm_member(&root, "packages/a"), Some(&root)).unwrap();
        assert_eq!(included.root, root);
        assert_eq!(included.lock, Some(root.join("package-lock.json")));

        let excluded = npm_member(&root, "packages/excluded");
        let owner = npm_lock_owner(&excluded, Some(&root)).unwrap();
        assert_eq!(owner.root, excluded.root);
        assert!(owner.lock.is_none());
    }

    #[test]
    fn npm_workspaces_reinclude_a_previously_excluded_member() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        // npm evaluates the list in order, so the final `packages/b` revokes the
        // earlier exclusion. Splitting this into one include set and one exclude
        // set would drop `b` and make it look like an independent project.
        write(
            &root,
            "package.json",
            r#"{"workspaces":["packages/*","!packages/b","packages/b"]}"#,
        );
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        for member in ["a", "b"] {
            write(&root, &format!("packages/{member}/package.json"), "{}");
        }

        for member in ["a", "b"] {
            let owner = npm_lock_owner(
                &npm_member(&root, &format!("packages/{member}")),
                Some(&root),
            )
            .unwrap();
            assert_eq!(owner.root, root, "{member}");
            assert_eq!(owner.lock, Some(root.join("package-lock.json")), "{member}");
        }
    }

    #[test]
    fn npm_workspaces_reinclude_only_when_the_include_string_matches_the_exclusion() {
        // npm matches the re-including *pattern string* against the exclusion
        // glob, not the directories each expands to. `packages/?` therefore does
        // not revoke `!packages/b`, even though the directory `packages/b`
        // matches `packages/?`.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "package.json",
            r#"{"workspaces":["packages/*","!packages/b","packages/?"]}"#,
        );
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        for member in ["a", "b"] {
            write(&root, &format!("packages/{member}/package.json"), "{}");
        }

        let included = npm_lock_owner(&npm_member(&root, "packages/a"), Some(&root)).unwrap();
        assert_eq!(included.root, root);
        assert_eq!(included.lock, Some(root.join("package-lock.json")));

        let excluded = npm_member(&root, "packages/b");
        let owner = npm_lock_owner(&excluded, Some(&root)).unwrap();
        assert_eq!(owner.root, excluded.root);
        assert!(owner.lock.is_none());
    }

    #[test]
    fn npm_workspaces_reinclude_after_excluding_the_whole_tree() {
        // `!packages/*` excludes every member, but the later literal
        // `packages/b` matches that exclusion glob and revokes it, so both
        // members return.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "package.json",
            r#"{"workspaces":["packages/*","!packages/*","packages/b"]}"#,
        );
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        for member in ["a", "b"] {
            write(&root, &format!("packages/{member}/package.json"), "{}");
        }

        for member in ["a", "b"] {
            let owner = npm_lock_owner(
                &npm_member(&root, &format!("packages/{member}")),
                Some(&root),
            )
            .unwrap();
            assert_eq!(owner.root, root, "{member}");
            assert_eq!(owner.lock, Some(root.join("package-lock.json")), "{member}");
        }
    }

    #[test]
    fn npm_malformed_ancestor_manifest_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "package.json", "{not json");
        write(&root, "workspaces/config/package.json", "{}");

        let member = npm_member(&root, "workspaces/config");
        let error = match npm_lock_owner(&member, Some(&root)) {
            Ok(_) => panic!("a malformed ancestor manifest must be reported"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("package.json"), "{error}");
    }

    #[test]
    fn npm_without_a_ceiling_does_not_search_upward() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "package.json", r#"{"workspaces":["workspaces/*"]}"#);
        write(
            &root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        write(&root, "workspaces/config/package.json", "{}");

        let member = npm_member(&root, "workspaces/config");
        let owner = npm_lock_owner(&member, None).unwrap();
        assert_eq!(owner.root, member.root);
        assert!(owner.lock.is_none());
        assert!(owner.inputs.is_empty());

        // A ceiling below the declaring ancestor also stops the search.
        let owner = npm_lock_owner(&member, Some(&root.join("workspaces"))).unwrap();
        assert!(owner.lock.is_none());
        assert!(owner.inputs.is_empty());
    }
}
