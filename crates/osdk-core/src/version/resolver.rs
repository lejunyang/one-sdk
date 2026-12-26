//! Active tool resolution shared by CLI, shim and dependency execution.
//! Source-kind priority is configurable; each kind chooses its nearest entry.
//! Explicit requests and lock replay bypass this project-selection policy.

pub mod selection;

#[cfg(test)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[cfg(test)]
use crate::config::{parse_tool_versions, PROJECT_CONFIG_NAMES};

/// A resolved active version for a tool, plus where it came from.
#[derive(Debug, Clone)]
pub struct ActiveVersion {
    pub tool: String,
    /// The raw version spec string (e.g. "20", "lts", "20.11.1").
    pub spec: String,
    pub source: VersionOrigin,
    pub is_range: bool,
    /// The lock supplied an exact install identity that bypasses version aliases.
    pub(super) has_exact_lock_identity: bool,
    /// Versions to fall back to, in order, when `spec` has no install: the
    /// rest of an asdf `.tool-versions` line (`nodejs 20.11.1 18.19.0`) or of
    /// a multi-line pyenv `.python-version`. Both tools use the first entry
    /// that is installed; see [`ActiveVersion::choose_installed`].
    pub fallbacks: Vec<String>,
}

impl ActiveVersion {
    pub fn expand_alias(
        &self,
        config: &crate::config::Config,
        spec: &str,
    ) -> crate::Result<String> {
        if self.has_exact_lock_identity {
            Ok(spec.to_owned())
        } else {
            config.expand_alias(&self.tool, spec)
        }
    }

    /// The declaration and its ordered asdf or pyenv fallbacks.
    pub fn candidates(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.spec)
            .chain(&self.fallbacks)
            .map(String::as_str)
    }

    /// The spec to run: the declared one when `installed` accepts it, else
    /// the first fallback that it accepts, else the declared one (which is
    /// then reported as not installed, naming what the file asked for first).
    pub fn choose_installed(&self, installed: impl Fn(&str) -> bool) -> String {
        if self.fallbacks.is_empty() {
            return self.spec.clone();
        }
        self.candidates()
            .find(|candidate| installed(candidate))
            .unwrap_or(&self.spec)
            .to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionOrigin {
    ProjectConfig(PathBuf),
    ToolVersions(PathBuf),
    IdiomaticFile(PathBuf),
    ProjectMetadata(PathBuf),
    GlobalConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManagerRequest {
    pub manager: String,
    pub version: String,
    pub source: PathBuf,
}

/// Read the package-manager declaration from one specific `package.json`.
///
/// Unlike [`resolve_package_manager`], this helper does not walk ancestors and
/// does not restrict the manager name. Callers that treat the nearest manifest
/// as a hard project boundary can therefore inspect that exact declaration and
/// apply their own supported-manager policy. `packageManager` wins over
/// `devEngines.packageManager`, matching Node/Corepack conventions.
pub fn package_manager_from_package_json(
    path: &Path,
) -> Result<Option<PackageManagerRequest>, String> {
    let text = crate::fs::read_text_without_bom(path).map_err(|error| {
        crate::t!(
            "err.package_manager_manifest_read",
            path = path.display(),
            error = error
        )
    })?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        crate::t!(
            "err.package_manager_manifest_parse",
            path = path.display(),
            error = error
        )
    })?;

    if let Some(value) = value.get("packageManager") {
        let raw = value
            .as_str()
            .ok_or_else(|| crate::t!("err.package_manager_field_type", path = path.display()))?;
        return parse_package_manager_declaration(raw, path.to_path_buf()).map(Some);
    }

    let Some(package_manager) = value
        .get("devEngines")
        .and_then(|value| value.get("packageManager"))
    else {
        return Ok(None);
    };
    let package_manager = if let Some(items) = package_manager.as_array() {
        items.first().ok_or_else(|| {
            crate::t!(
                "err.package_manager_dev_engines_empty",
                path = path.display()
            )
        })?
    } else {
        package_manager
    };
    let manager = package_manager
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| crate::t!("err.package_manager_name_missing", path = path.display()))?;
    let version = package_manager
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| crate::t!("err.package_manager_version_missing", path = path.display()))?;
    parse_package_manager_declaration_parts(manager, version, path.to_path_buf()).map(Some)
}

#[cfg(test)]
pub fn resolve_package_manager(start_dir: &Path) -> Result<Option<PackageManagerRequest>, String> {
    for directory in start_dir.ancestors() {
        for name in PROJECT_CONFIG_NAMES {
            let path = directory.join(name);
            if path.is_file() {
                if let Some((manager, version)) = read_project_package_manager(&path) {
                    return configured_package_manager(&manager, &version, path).map(Some);
                }
            }
        }
    }
    for directory in start_dir.ancestors() {
        let path = directory.join("package.json");
        if !path.is_file() {
            continue;
        }
        if let Some(request) = package_manager_from_package_json(&path)? {
            return validate_supported_package_manager(request).map(Some);
        }
    }
    Ok(None)
}

#[cfg(test)]
fn read_project_package_manager(path: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    let tools = value.get("tools")?;
    for manager in ["npm", "pnpm", "yarn"] {
        if let Some(value) = tools.get(manager) {
            if let Some(version) = read_tool_value(value) {
                return Some((manager.into(), version));
            }
        }
    }
    None
}

fn parse_package_manager_declaration(
    raw: &str,
    source: PathBuf,
) -> Result<PackageManagerRequest, String> {
    let Some((manager, version)) = raw.split_once('@') else {
        return Err(crate::t!(
            "err.package_manager_declaration_invalid",
            path = source.display()
        ));
    };
    parse_package_manager_declaration_parts(manager, version, source)
}

#[cfg(test)]
fn configured_package_manager(
    manager: &str,
    version: &str,
    source: PathBuf,
) -> Result<PackageManagerRequest, String> {
    let manager = manager.trim();
    let version = version.trim();
    validate_package_manager_name(manager, &source)?;
    if version.is_empty() {
        return Err(crate::t!(
            "err.package_manager_version_missing",
            path = source.display()
        ));
    }
    Ok(PackageManagerRequest {
        manager: manager.to_ascii_lowercase(),
        version: version.to_string(),
        source,
    })
}

#[cfg(test)]
fn validate_supported_package_manager(
    request: PackageManagerRequest,
) -> Result<PackageManagerRequest, String> {
    if matches!(request.manager.as_str(), "npm" | "pnpm" | "yarn") {
        Ok(request)
    } else {
        Err(crate::t!(
            "err.package_manager_unsupported",
            path = request.source.display(),
            manager = request.manager
        ))
    }
}

fn validate_package_manager_name(manager: &str, source: &Path) -> Result<(), String> {
    if manager.is_empty()
        || manager.contains(char::is_whitespace)
        || manager.contains(['/', '\\', '#', '+'])
    {
        return Err(crate::t!(
            "err.package_manager_name_invalid",
            path = source.display(),
            manager = manager
        ));
    }
    Ok(())
}

pub(crate) fn exact_manager_version(version: &str) -> bool {
    !version.contains('+') && semver::Version::parse(version).is_ok()
}

fn parse_package_manager_declaration_parts(
    manager: &str,
    version: &str,
    source: PathBuf,
) -> Result<PackageManagerRequest, String> {
    let manager = manager.trim();
    let version = version.trim();
    validate_package_manager_name(manager, &source)?;
    if !exact_manager_version(version) {
        return Err(crate::t!(
            "err.package_manager_version_not_exact",
            path = source.display(),
            manager = manager,
            version = version
        ));
    }
    Ok(PackageManagerRequest {
        manager: manager.to_ascii_lowercase(),
        version: version.to_string(),
        source,
    })
}

/// Resolve the active spec for `tool`, walking up from `start_dir`. Global
/// config pins are consulted last. `idiomatic` maps a tool to its idiomatic
/// filenames.
#[cfg(test)]
pub fn resolve_active(
    tool: &str,
    start_dir: &Path,
    global_tools: &BTreeMap<String, String>,
    idiomatic_files: &[&str],
) -> Option<ActiveVersion> {
    if matches!(tool, "npm" | "pnpm" | "yarn") {
        if let Ok(Some(package_manager)) = resolve_package_manager(start_dir) {
            if package_manager.manager == tool {
                return Some(ActiveVersion {
                    tool: tool.into(),
                    spec: package_manager.version,
                    source: VersionOrigin::ProjectMetadata(package_manager.source),
                    is_range: false,
                    has_exact_lock_identity: false,
                    fallbacks: Vec::new(),
                });
            }
        }
    }
    let ancestors: Vec<&Path> = start_dir.ancestors().collect();

    // 1. project config
    for dir in &ancestors {
        for name in PROJECT_CONFIG_NAMES {
            let p = dir.join(name);
            if p.is_file() {
                if let Some(spec) = read_project_tool(&p, tool) {
                    return Some(ActiveVersion {
                        tool: tool.to_string(),
                        spec,
                        source: VersionOrigin::ProjectConfig(p),
                        is_range: false,
                        has_exact_lock_identity: false,
                        fallbacks: Vec::new(),
                    });
                }
            }
        }
    }

    // 2. .tool-versions
    for dir in &ancestors {
        let tv = dir.join(".tool-versions");
        if tv.is_file() {
            if let Ok(text) = crate::fs::read_text_without_bom(&tv) {
                let map = parse_tool_versions(&text);
                if let Some(spec) = map.get(tool) {
                    return Some(ActiveVersion {
                        tool: tool.to_string(),
                        spec: spec.clone(),
                        source: VersionOrigin::ToolVersions(tv),
                        is_range: false,
                        has_exact_lock_identity: false,
                        fallbacks: Vec::new(),
                    });
                }
            }
        }
    }

    // 3. idiomatic files, preserving each backend's declared priority.
    for name in idiomatic_files {
        for dir in &ancestors {
            let p = dir.join(name);
            if p.is_file() {
                if let Some(spec) = read_idiomatic(&p) {
                    return Some(ActiveVersion {
                        tool: tool.to_string(),
                        spec,
                        source: VersionOrigin::IdiomaticFile(p),
                        is_range: false,
                        has_exact_lock_identity: false,
                        fallbacks: Vec::new(),
                    });
                }
            }
        }
    }

    // 4. structured project metadata.
    if tool == "node" {
        for dir in &ancestors {
            let package = dir.join("package.json");
            if package.is_file() {
                if let Some(spec) = read_node_package(&package) {
                    return Some(ActiveVersion {
                        tool: tool.to_string(),
                        spec,
                        source: VersionOrigin::ProjectMetadata(package),
                        is_range: true,
                        has_exact_lock_identity: false,
                        fallbacks: Vec::new(),
                    });
                }
            }
        }
    }

    // 5. global config
    global_tools.get(tool).map(|spec| ActiveVersion {
        tool: tool.to_string(),
        spec: spec.clone(),
        source: VersionOrigin::GlobalConfig,
        is_range: false,
        has_exact_lock_identity: false,
        fallbacks: Vec::new(),
    })
}

/// Apply one shared policy to tool selection. Explicit CLI requests and lock
/// replay bypass this resolver and retain their authority.
///
/// The winner is narrowed to the version `osdk.lock` recorded for the same
/// declaration (see [`super::lock_pin`]): this is what running a tool uses.
pub fn resolve_active_config(
    tool: &str,
    start_dir: &Path,
    config: &crate::config::Config,
    idiomatic_files: &[&str],
) -> crate::Result<Option<ActiveVersion>> {
    Ok(resolve_selection(tool, start_dir, config, idiomatic_files)?.winner)
}

/// [`resolve_active_config`] without the lock: the declaration as written,
/// for callers that install, write the lock, or edit the config.
pub fn resolve_active_config_declared(
    tool: &str,
    start_dir: &Path,
    config: &crate::config::Config,
    idiomatic_files: &[&str],
) -> crate::Result<Option<ActiveVersion>> {
    Ok(resolve_selection_declared(tool, start_dir, config, idiomatic_files)?.winner)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SelectionEvidence {
    pub tool: String,
    pub path: Option<PathBuf>,
    pub field: String,
    pub category: crate::config::ToolSource,
    pub status: String,
    pub reason: String,
}
#[derive(Debug, Clone)]
pub struct ToolSelection {
    pub winner: Option<ActiveVersion>,
    pub evidence: Vec<SelectionEvidence>,
}
impl ToolSelection {
    pub fn explain(&self) -> String {
        serde_json::to_string(&self.evidence).expect("selection evidence serializes")
    }
}
/// Only show numeric selectors in diagnostics, including lock evidence.
/// Opaque aliases, channels and URLs may contain credentials.
pub(crate) fn safe_selector(value: &str) -> &str {
    if value.len() <= 256
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || ".xX* +-<>=~^|".contains(c))
    {
        value
    } else {
        "[opaque selector]"
    }
}

/// Select the active declaration and narrow it to the locked version.
pub fn resolve_selection(
    tool: &str,
    cwd: &Path,
    config: &crate::config::Config,
    files: &[&str],
) -> crate::Result<ToolSelection> {
    let mut selection = resolve_selection_declared(tool, cwd, config, files)?;
    if let Some(winner) = selection.winner.as_mut() {
        let declared = winner.spec.clone();
        super::lock_pin::pin_to_lock(config, cwd, winner);
        if winner.spec != declared {
            if let Some(evidence) = selection
                .evidence
                .iter_mut()
                .find(|evidence| evidence.status == "winner")
            {
                evidence.reason = format!(
                    "{}; osdk.lock resolved `{}` to {}",
                    evidence.reason,
                    safe_selector(&declared),
                    safe_selector(&winner.spec)
                );
            }
        }
    }
    Ok(selection)
}

/// Select the active declaration as written, without consulting the lock.
pub fn resolve_selection_declared(
    tool: &str,
    cwd: &Path,
    config: &crate::config::Config,
    files: &[&str],
) -> crate::Result<ToolSelection> {
    let candidates = selection::candidates(tool, cwd, config, files)?;
    let selected = candidates
        .iter()
        .position(|c| !c.shadowed_layer && !c.ignored);
    let winner = selected.map(|i| candidates[i].active.clone());
    let evidence = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| SelectionEvidence {
            tool: tool.to_string(),
            path: c.path.clone(),
            field: c.field.clone(),
            category: c.kind,
            status: if c.ignored {
                "ignored"
            } else if Some(i) == selected {
                "winner"
            } else {
                "shadowed"
            }
            .into(),
            reason: if c.ignored {
                "declaration belongs to another tool; value not interpreted"
            } else if Some(i) == selected {
                "highest-priority applicable declaration"
            } else if c.shadowed_layer {
                "nearer declaration or explicit osdk layer overrides this entry"
            } else {
                "lower source priority"
            }
            .into(),
        })
        .collect();
    Ok(ToolSelection { winner, evidence })
}

/// Project manager auto-selection uses the same ordered candidates as version
/// selection. Explicit deps provider/installer and native lock semantics remain
/// with their callers, rather than being reinterpreted here.
pub fn resolve_package_manager_config(
    cwd: &Path,
    config: &crate::config::Config,
) -> crate::Result<Option<PackageManagerRequest>> {
    let mut candidates = Vec::new();
    for tool in ["npm", "pnpm", "yarn"] {
        candidates.extend(
            selection::manager_candidates(tool, cwd, config)?
                .into_iter()
                .filter(|c| {
                    !c.shadowed_layer && !c.ignored && c.kind != crate::config::ToolSource::Global
                }),
        );
    }
    let order = config.settings.precedence.ordered_tool_sources();
    candidates.sort_by_key(|c| {
        (
            order.iter().position(|k| *k == c.kind).unwrap(),
            c.path
                .as_ref()
                .and_then(|p| p.parent())
                .and_then(|p| cwd.ancestors().position(|a| a == p))
                .unwrap_or(usize::MAX),
        )
    });
    // Native manager fields have one nearest identity across all manager names.
    // A parent's pnpm declaration is not a competing identity for a child's yarn.
    let mut native_kinds = Vec::new();
    candidates.retain(|c| {
        if matches!(
            c.kind,
            crate::config::ToolSource::PackageManager
                | crate::config::ToolSource::DevPackageManager
        ) {
            if native_kinds.contains(&c.kind) {
                return false;
            }
            native_kinds.push(c.kind);
        }
        true
    });
    if config.settings.precedence.tool_conflicts == crate::config::ToolConflictPolicy::Error {
        let native: Vec<_> = candidates
            .iter()
            .filter(|c| {
                matches!(
                    c.kind,
                    crate::config::ToolSource::PackageManager
                        | crate::config::ToolSource::DevPackageManager
                )
            })
            .collect();
        if native.iter().any(|c| {
            native
                .first()
                .is_some_and(|first| first.active.tool != c.active.tool)
        }) {
            return Err(crate::Error::config(
                "conflicting package manager identities in package.json declarations",
            ));
        }
    }
    Ok(candidates
        .into_iter()
        .next()
        .map(|c| PackageManagerRequest {
            manager: c.active.tool,
            version: c.active.spec,
            source: c.path.unwrap_or_else(|| cwd.to_path_buf()),
        }))
}

#[cfg(test)]
fn read_project_tool(path: &Path, tool: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    read_tool_value(value.get("tools")?.get(tool)?)
}

#[cfg(test)]
fn read_tool_value(value: &toml::Value) -> Option<String> {
    value.as_str().map(str::to_string).or_else(|| {
        value
            .get("version")
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    })
}

/// Read a simple idiomatic version file (`.nvmrc`, `.python-version`, ...).
/// Takes the first non-empty, non-comment line and trims a leading `v`.
/// SDKMAN identifier suffix -> Foojay distribution id, for `.sdkmanrc`.
///
/// SDKMAN names a JDK `<version>-<vendor>` (`21.0.2-tem`); osdk spells the same
/// thing `<distribution>-<version>` (`temurin-21.0.2`). Only vendors with an
/// unambiguous Foojay id are listed; anything else is rejected rather than
/// silently resolved to Temurin, which would install a different JDK than the
/// file names.
const SDKMAN_JAVA_VENDORS: &[(&str, &str)] = &[
    ("tem", "temurin"),
    ("zulu", "zulu"),
    ("amzn", "corretto"),
    ("librca", "liberica"),
    ("nik", "liberica_native"),
    ("ms", "microsoft"),
    ("graalce", "graalvm_community"),
    ("oracle", "oracle"),
    ("open", "oracle_open_jdk"),
    ("sapmchn", "sap_machine"),
    ("sem", "semeru"),
    ("albba", "dragonwell"),
    ("kona", "kona"),
    ("mandrel", "mandrel"),
    ("bisheng", "bisheng"),
    ("jbr", "jetbrains"),
    ("trava", "trava"),
];

/// The `java=` entry of an `.sdkmanrc`, translated to an osdk Java spec.
///
/// `Ok(None)` when the file pins no Java (it may pin only `maven=` or
/// `gradle=`); `Err` with the offending value when the entry cannot be honored
/// exactly. A bare version (`java=21`) is accepted as-is.
pub(crate) fn sdkman_java(text: &str) -> Result<Option<String>, String> {
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "java" {
            continue;
        }
        let value = value.trim();
        if value.is_empty() || value.contains(char::is_whitespace) {
            return Err(value.to_string());
        }
        let Some((version, vendor)) = value.rsplit_once('-') else {
            return Ok(Some(value.to_string()));
        };
        // JavaFX / CRaC builds are separate Foojay packages osdk does not select.
        if version.contains(".fx") || version.contains(".crac") {
            return Err(value.to_string());
        }
        return SDKMAN_JAVA_VENDORS
            .iter()
            .find(|(suffix, _)| *suffix == vendor)
            .map(|(_, distribution)| Some(format!("{distribution}-{version}")))
            .ok_or_else(|| value.to_string());
    }
    Ok(None)
}

fn read_idiomatic(path: &Path) -> Option<String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let text = crate::fs::read_text_without_bom(path).ok()?;

    // Structured files need real parsing, not first-line heuristics.
    match name {
        // rust-toolchain.toml: [toolchain] channel = "1.79.0" | "stable"
        "rust-toolchain.toml" => {
            if let Ok(v) = toml::from_str::<toml::Value>(&text) {
                if let Some(ch) = v
                    .get("toolchain")
                    .and_then(|t| t.get("channel"))
                    .and_then(|c| c.as_str())
                {
                    return Some(ch.to_string());
                }
            }
            // legacy `rust-toolchain` may itself be TOML or a bare string;
            // fall through to plain handling.
        }
        // legacy `rust-toolchain` (no extension): a bare channel string, but
        // could also be TOML. Try TOML first.
        "rust-toolchain" => {
            if let Ok(v) = toml::from_str::<toml::Value>(&text) {
                if let Some(ch) = v
                    .get("toolchain")
                    .and_then(|t| t.get("channel"))
                    .and_then(|c| c.as_str())
                {
                    return Some(ch.to_string());
                }
            }
        }
        // go.mod: the `go 1.22` directive.
        "go.mod" => {
            for line in text.lines() {
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("go ") {
                    let v = rest.trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
            return None;
        }
        ".sdkmanrc" => return sdkman_java(&text).ok().flatten(),
        _ => {}
    }

    // Plain single-value files (.nvmrc, .python-version, .java-version, ...).
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let v = line.trim_start_matches('v').trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

#[cfg(test)]
fn read_node_package(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("engines")
        .and_then(|engines| engines.get("node"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            let runtime = value.get("devEngines")?.get("runtime")?;
            let runtime = runtime
                .as_array()
                .and_then(|items| {
                    items.iter().find(|item| {
                        item.get("name").and_then(serde_json::Value::as_str) == Some("node")
                    })
                })
                .unwrap_or(runtime);
            let name = runtime
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("node");
            if name != "node" {
                return None;
            }
            runtime
                .get("version")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn project_config_beats_global() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = std::fs::File::create(dir.join("osdk.toml")).unwrap();
        writeln!(f, "[tools]\nnode = \"20.11.1\"").unwrap();

        let mut global = BTreeMap::new();
        global.insert("node".to_string(), "18".to_string());

        let av = resolve_active("node", &dir, &global, &[".nvmrc"]).unwrap();
        assert_eq!(av.spec, "20.11.1");
        assert!(matches!(av.source, VersionOrigin::ProjectConfig(_)));
    }

    #[test]
    fn nvmrc_resolved_when_no_config() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".nvmrc"), "v20.11.1\n").unwrap();

        let global = BTreeMap::new();
        let av = resolve_active("node", &dir, &global, &[".nvmrc", ".node-version"]).unwrap();
        assert_eq!(av.spec, "20.11.1");
        assert!(matches!(av.source, VersionOrigin::IdiomaticFile(_)));
    }

    #[test]
    fn node_package_engines_and_dev_engines_are_resolved_last() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"engines":{"node":">=20 <23"},"devEngines":{"runtime":{"name":"node","version":"^22.0.0"}}}"#,
        )
        .unwrap();

        let global = BTreeMap::new();
        let active = resolve_active("node", &dir, &global, &[".nvmrc", ".node-version"]).unwrap();
        assert_eq!(active.spec, ">=20 <23");
        assert!(matches!(active.source, VersionOrigin::ProjectMetadata(_)));

        std::fs::write(
            dir.join("package.json"),
            r#"{"devEngines":{"runtime":{"name":"node","version":"^22.0.0"}}}"#,
        )
        .unwrap();
        let active = resolve_active("node", &dir, &global, &[".nvmrc", ".node-version"]).unwrap();
        assert_eq!(active.spec, "^22.0.0");
    }

    #[test]
    fn package_manager_field_and_dev_engines_parse_exact_versions() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("package.json"),
            r#"{"packageManager":"pnpm@9.15.0","devEngines":{"packageManager":{"name":"yarn","version":"4.10.3"}}}"#,
        )
        .unwrap();
        let selected = resolve_package_manager(temp.path()).unwrap().unwrap();
        assert_eq!(selected.manager, "pnpm");
        assert_eq!(selected.version, "9.15.0");

        std::fs::write(
            temp.path().join("package.json"),
            r#"{"devEngines":{"packageManager":{"name":"yarn","version":"4.10.3"}}}"#,
        )
        .unwrap();
        let selected = resolve_package_manager(temp.path()).unwrap().unwrap();
        assert_eq!(selected.manager, "yarn");
        assert_eq!(selected.version, "4.10.3");
    }

    #[test]
    fn exact_package_json_helper_stays_at_one_manifest_and_preserves_unknown_manager() {
        let temporary = tempfile::tempdir().unwrap();
        let package = temporary.path().join("package.json");
        std::fs::write(&package, r#"{"packageManager":"bun@1.2.3"}"#).unwrap();

        let selected = package_manager_from_package_json(&package)
            .unwrap()
            .unwrap();
        assert_eq!(selected.manager, "bun");
        assert_eq!(selected.version, "1.2.3");
        assert_eq!(selected.source, package);
    }

    #[test]
    fn project_package_manager_uses_normal_tool_version_selectors() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("osdk.toml"), "[tools]\npnpm = \"9\"\n").unwrap();

        let selected = resolve_package_manager(temp.path()).unwrap().unwrap();
        assert_eq!(selected.manager, "pnpm");
        assert_eq!(selected.version, "9");

        std::fs::write(
            temp.path().join("osdk.toml"),
            "[tools]\nnpm = { version = \"11.5\" }\n",
        )
        .unwrap();
        let selected = resolve_package_manager(temp.path()).unwrap().unwrap();
        assert_eq!(selected.manager, "npm");
        assert_eq!(selected.version, "11.5");

        std::fs::remove_file(temp.path().join("osdk.toml")).unwrap();
        std::fs::write(
            temp.path().join("package.json"),
            r#"{"packageManager":"pnpm@9"}"#,
        )
        .unwrap();
        assert!(resolve_package_manager(temp.path()).is_err());
    }

    #[test]
    fn project_tools_beat_package_manager_and_invalid_values_fail() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("osdk.toml"), "[tools]\nnpm = \"11.5.2\"\n").unwrap();
        std::fs::write(
            temp.path().join("package.json"),
            r#"{"packageManager":"pnpm@9.15.0"}"#,
        )
        .unwrap();
        let selected = resolve_package_manager(temp.path()).unwrap().unwrap();
        assert_eq!(selected.manager, "npm");
        assert_eq!(selected.version, "11.5.2");

        std::fs::remove_file(temp.path().join("osdk.toml")).unwrap();
        for value in [
            "pnpm",
            "bun@1.2.3",
            "npm@https://example.test/npm.tgz",
            "yarn@4.0.0+sha",
        ] {
            std::fs::write(
                temp.path().join("package.json"),
                format!(r#"{{"packageManager":"{value}"}}"#),
            )
            .unwrap();
            assert!(resolve_package_manager(temp.path()).is_err(), "{value}");
        }
    }

    #[test]
    fn package_manager_errors_render_in_chinese() {
        let invalid = crate::i18n::interpolate(
            &crate::i18n::trl(
                crate::i18n::Lang::Zh,
                "err.package_manager_version_not_exact",
            ),
            &[
                ("path", "/repo/package.json"),
                ("manager", "npm"),
                ("version", "latest"),
            ],
        );
        assert_eq!(
            invalid,
            "/repo/package.json 中的包管理器 `npm` 必须使用不含 URL/hash 后缀的精确 semver：`latest`"
        );
    }

    #[test]
    fn structured_project_tool_version_is_resolved() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("osdk.toml"),
            "[tools]\nnode = { version = \"20.11.1\", engine = \"node\" }\nnpm = { version = \"11.5.2\", allow_builds = [\"esbuild\"] }\n",
        )
        .unwrap();

        let global = BTreeMap::new();
        let active = resolve_active("node", &dir, &global, &[".nvmrc"]).unwrap();
        assert_eq!(active.spec, "20.11.1");

        let package_manager = resolve_package_manager(&dir).unwrap().unwrap();
        assert_eq!(package_manager.manager, "npm");
        assert_eq!(package_manager.version, "11.5.2");
    }

    #[test]
    fn node_version_files_beat_package_json_and_invalid_ranges_are_preserved_for_validation() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join(".node-version"), "21.7.3\n").unwrap();
        std::fs::write(
            td.path().join("package.json"),
            r#"{"engines":{"node":"definitely-not-semver"}}"#,
        )
        .unwrap();
        let global = BTreeMap::new();
        let active =
            resolve_active("node", td.path(), &global, &[".nvmrc", ".node-version"]).unwrap();
        assert_eq!(active.spec, "21.7.3");

        std::fs::remove_file(td.path().join(".node-version")).unwrap();
        let active =
            resolve_active("node", td.path(), &global, &[".nvmrc", ".node-version"]).unwrap();
        assert_eq!(active.spec, "definitely-not-semver");
        assert!(active.is_range);
    }

    #[test]
    fn walks_up_to_parent() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join(".tool-versions"), "go 1.22.5\n").unwrap();
        let nested = td.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();

        let global = BTreeMap::new();
        let av = resolve_active("go", &nested, &global, &[]).unwrap();
        assert_eq!(av.spec, "1.22.5");
        assert!(matches!(av.source, VersionOrigin::ToolVersions(_)));
    }

    #[test]
    fn higher_priority_parent_file_beats_lower_priority_child_file() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join("osdk.toml"), "[tools]\nnode = \"22\"\n").unwrap();
        let nested = td.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join(".nvmrc"), "20\n").unwrap();
        std::fs::write(nested.join("package.json"), r#"{"engines":{"node":"18"}}"#).unwrap();

        let active = resolve_active(
            "node",
            &nested,
            &BTreeMap::new(),
            &[".nvmrc", ".node-version"],
        )
        .unwrap();
        assert_eq!(active.spec, "22");
        assert!(matches!(active.source, VersionOrigin::ProjectConfig(_)));
    }

    #[test]
    fn falls_back_to_global() {
        let td = tempfile::tempdir().unwrap();
        let mut global = BTreeMap::new();
        global.insert("node".to_string(), "18".to_string());
        let av = resolve_active("node", td.path(), &global, &[]).unwrap();
        assert_eq!(av.spec, "18");
        assert_eq!(av.source, VersionOrigin::GlobalConfig);
    }

    #[test]
    fn rust_toolchain_toml_channel_parsed() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(
            td.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.79.0\"\ncomponents = [\"clippy\"]\n",
        )
        .unwrap();
        let global = BTreeMap::new();
        let av = resolve_active("rust", td.path(), &global, &["rust-toolchain.toml"]).unwrap();
        assert_eq!(av.spec, "1.79.0");
    }

    #[test]
    fn go_mod_directive_parsed() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(
            td.path().join("go.mod"),
            "module example.com/x\n\ngo 1.22\n\nrequire foo v1.0.0\n",
        )
        .unwrap();
        let global = BTreeMap::new();
        let av = resolve_active("go", td.path(), &global, &["go.mod"]).unwrap();
        assert_eq!(av.spec, "1.22");
    }
}

#[cfg(test)]
mod precedence_tests {
    use super::*;
    use crate::config::{Config, SourcePrecedence};
    #[test]
    fn precedence_preserves_origins_and_explicit_inheritance() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let child = root.join("app");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(
            root.join("osdk.toml"),
            "[tools]\nnode='22'\n[settings.precedence]\ntools='native'\n",
        )
        .unwrap();
        std::fs::write(child.join("osdk.toml"), "extends='../osdk.toml'\n").unwrap();
        std::fs::write(child.join(".nvmrc"), "20.11.1\n").unwrap();
        let mut config = Config::load(&temp.path().join("absent"), &child).unwrap();
        let native = resolve_active_config("node", &child, &config, &[".nvmrc"])
            .unwrap()
            .unwrap();
        assert_eq!(native.spec, "20.11.1");
        assert!(matches!(native.source, VersionOrigin::IdiomaticFile(_)));
        config.settings.precedence.tools = SourcePrecedence::Osdk;
        let osdk = resolve_active_config("node", &child, &config, &[".nvmrc"])
            .unwrap()
            .unwrap();
        assert_eq!(osdk.spec, "22");
        assert!(matches!(osdk.source, VersionOrigin::ProjectConfig(_)));
    }
    #[test]
    fn node_runtime_and_package_manager_are_separate_native_candidates() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("package.json"),
            r#"{"engines":{"node":">=20 <23"},"packageManager":"pnpm@10.5.0"}"#,
        )
        .unwrap();
        let config = Config::default();
        let node = resolve_active_config("node", temp.path(), &config, &[])
            .unwrap()
            .unwrap();
        assert!(node.is_range);
        assert_eq!(node.spec, ">=20 <23");
        let pnpm = resolve_active_config("pnpm", temp.path(), &config, &[])
            .unwrap()
            .unwrap();
        assert_eq!(pnpm.spec, "10.5.0");
        assert!(!pnpm.is_range);
    }
    #[test]
    fn sdkmanrc_java_entry_maps_vendor_suffix_to_distribution() {
        let config = Config::default();
        let files = &[".java-version", ".sdkmanrc"];
        let select = |text: &str| {
            let temp = tempfile::tempdir().unwrap();
            std::fs::write(temp.path().join(".sdkmanrc"), text).unwrap();
            resolve_active_config("java", temp.path(), &config, files).map(|v| v.map(|v| v.spec))
        };
        // SDKMAN's own multi-key format, as `sdk env init` writes it.
        let sdkman =
            "# Enable auto-env through the sdkman_auto_env config\njava=21.0.2-tem\nmaven=3.9.6\n";
        assert_eq!(select(sdkman).unwrap().as_deref(), Some("temurin-21.0.2"));
        assert_eq!(
            select("java=17.0.10-amzn\n").unwrap().as_deref(),
            Some("corretto-17.0.10")
        );
        assert_eq!(
            select("java=21.0.2-graalce\n").unwrap().as_deref(),
            Some("graalvm_community-21.0.2")
        );
        assert_eq!(select("java = 21\n").unwrap().as_deref(), Some("21"));
        // No Java pinned: not this tool's declaration, not an error.
        assert_eq!(select("maven=3.9.6\n").unwrap(), None);
        // An unknown vendor or a JavaFX build must not quietly become Temurin.
        assert!(select("java=21.0.2-unknownvendor\n").is_err());
        assert!(select("java=21.0.2.fx-zulu\n").is_err());
    }
    #[test]
    fn tool_versions_accepts_the_asdf_plugin_names() {
        // `asdf set nodejs 20` writes `nodejs`, not `node`; `osdk install`
        // already resolved it through the CLI alias, so selection must agree or
        // the lock pins one version while shims run another.
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join(".tool-versions"),
            "nodejs 20.1.0\ngolang 1.22.3\n",
        )
        .unwrap();
        let config = Config::default();
        let spec = |tool| {
            resolve_active_config(tool, temp.path(), &config, &[])
                .unwrap()
                .map(|v| v.spec)
        };
        assert_eq!(spec("node").as_deref(), Some("20.1.0"));
        assert_eq!(spec("go").as_deref(), Some("1.22.3"));
    }

    #[test]
    fn tool_versions_names_are_registered_aliases() {
        let registry = crate::backend::registry::Registry::new();
        for (plugin, tool) in crate::config::TOOL_VERSIONS_PLUGIN_NAMES {
            assert_eq!(registry.get(plugin).unwrap().id(), *tool, "{plugin}");
        }
    }
    #[test]
    fn native_declarations_tolerate_a_leading_utf8_bom() {
        // Notepad and PowerShell's `-Encoding utf8` write a BOM; nvm, asdf and
        // Node's own package.json loader ignore it, so osdk must too.
        let config = Config::default();
        let cases: [(&str, &str, &str, &[&str]); 4] = [
            ("node", ".nvmrc", "\u{feff}20\n", &[".nvmrc"]),
            ("node", ".tool-versions", "\u{feff}node 20\n", &[]),
            (
                "node",
                "package.json",
                "\u{feff}{\"engines\":{\"node\":\"20\"}}",
                &[],
            ),
            (
                "python",
                ".python-version",
                "\u{feff}3.12\n",
                &[".python-version"],
            ),
        ];
        for (tool, file, text, files) in cases {
            let temp = tempfile::tempdir().unwrap();
            std::fs::write(temp.path().join(file), text).unwrap();
            let active = resolve_active_config(tool, temp.path(), &config, files)
                .unwrap_or_else(|error| panic!("{file}: {error}"))
                .unwrap_or_else(|| panic!("{file}: no selection"));
            assert_eq!(
                active.spec,
                if tool == "node" { "20" } else { "3.12" },
                "{file}"
            );
        }
    }
    #[test]
    fn invalid_native_declarations_are_errors_under_both_policies() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(".nvmrc"), "two versions\n").unwrap();
        let mut config = Config::default();
        for policy in [SourcePrecedence::Native, SourcePrecedence::Osdk] {
            config.settings.precedence.tools = policy;
            assert!(resolve_active_config("node", temp.path(), &config, &[".nvmrc"]).is_err());
        }
        std::fs::remove_file(temp.path().join(".nvmrc")).unwrap();
        std::fs::write(temp.path().join("package.json"), "{invalid").unwrap();
        assert!(resolve_active_config("node", temp.path(), &config, &[]).is_err());
        std::fs::write(
            temp.path().join("package.json"),
            r#"{"engines":{"node":22}}"#,
        )
        .unwrap();
        assert!(resolve_active_config("node", temp.path(), &config, &[]).is_err());
        std::fs::remove_file(temp.path().join("package.json")).unwrap();
        std::fs::write(temp.path().join(".tool-versions"), "node # missing version").unwrap();
        assert!(resolve_active_config("node", temp.path(), &config, &[]).is_err());
    }
}

pub fn explain_selection(
    tool: &str,
    cwd: &Path,
    config: &crate::config::Config,
    files: &[&str],
) -> crate::Result<String> {
    Ok(resolve_selection(tool, cwd, config, files)?.explain())
}
