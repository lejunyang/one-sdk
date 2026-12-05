//! Shared process-local package-source adapters. Never writes native config,
//! never retries a package-manager command, and never probes authenticated URLs.
use crate::backend::Ctx;
use crate::config::{RegistriesConfig, SourcePrecedence};
use crate::error::{Error, Result};
use crate::package_registry::{self, RegistryPlan};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// The name the adapters key on: a program's file name without a Windows
/// launcher suffix, whichever separator the command was written with.
///
/// `apply` and the freshness inventory ([`native_files`], [`invocation_files`])
/// must agree on it. A custom deps `run` may spell its program `uv.exe` or with
/// a path; adapting that as uv while hashing npm's native files left an edited
/// `uv.toml` looking fresh.
fn adapter_program(program: &str) -> &str {
    program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .trim_end_matches(".exe")
        .trim_end_matches(".cmd")
}

/// Resolve package sources for exec, shim and deps with the same native adapters.
/// Returned text is evidence only, never execution material.
pub async fn apply(
    ctx: &Ctx,
    cwd: &Path,
    program: &str,
    yarn_version: Option<&str>,
    args: &[String],
    env: &mut BTreeMap<String, String>,
) -> Result<String> {
    apply_with_environment(ctx, cwd, program, yarn_version, args, env, &|key| {
        std::env::var(key).ok()
    })
    .await
}
#[allow(clippy::too_many_arguments)]
async fn apply_with_environment(
    ctx: &Ctx,
    cwd: &Path,
    program: &str,
    yarn_version: Option<&str>,
    args: &[String],
    env: &mut BTreeMap<String, String>,
    ambient: &impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let program = adapter_program(program);
    if let Some(manager) = package_registry::manager_for_command(program, yarn_version) {
        let result = package_registry::plan(ctx, cwd, manager, program, args, |key| {
            env.get(key).cloned().or_else(|| ambient(key))
        })
        .await?;
        return match result {
            RegistryPlan::PassThrough { reason } => Ok(reason),
            RegistryPlan::Selected { url, .. } => {
                for key in package_registry::registry_envs(manager) {
                    env.insert(key.into(), url.clone());
                }
                Ok(format!(
                    "registries.npm selected via {manager}; packages={:?}",
                    ctx.config.settings.precedence.package_policy("npm")
                ))
            }
            RegistryPlan::Unavailable { .. } => Err(Error::config(
                "no reachable package registry: all candidates failed; command was not started",
            )),
        };
    }
    if program == "go" && args.first().is_some_and(|arg| arg == "mod") {
        if let Some(proxy) = &ctx.config.registries().go.proxy {
            let getenv = |key: &str| env.get(key).cloned().or_else(|| ambient(key));
            let native_env =
                crate::backend::go_env::config_file(&getenv).is_some_and(|path| path.is_file());
            if ctx.config.settings.precedence.package_policy("go") == SourcePrecedence::Native
                && native_env
            {
                return Ok(
                    "native Go environment file retained; effective GOPROXY resolved by Go".into(),
                );
            }
            if !proxy.is_empty() && !env.contains_key("GOPROXY") && ambient("GOPROXY").is_none() {
                env.insert("GOPROXY".into(), proxy.clone());
            }
        }
        return Ok("Go delegates proxy chains, credentials and fallback to GOPROXY".into());
    }
    if matches!(program, "yarn" | "yarnpkg") && yarn_version.is_none() {
        return Ok("Yarn major is unknown; native configuration preserved".into());
    }
    let uv_args = uv_command_args(args);
    if program != "uv" || !uv_fetch(uv_args) {
        return Ok("native command; no package-source adapter".into());
    }
    // Context-changing CLI flags are passed through, never interpreted against
    // the wrong project. CLI indexes and offline flags are authoritative.
    if args.iter().any(|arg| {
        [
            "--index",
            "--default-index",
            "--index-url",
            "--extra-index-url",
            "--no-index",
            "--find-links",
            "-i",
            "-f",
            "--offline",
            "--directory",
            "-C",
            "--project",
            "--config-file",
            "--no-config",
            "--env-file",
        ]
        .iter()
        .any(|flag| {
            arg == flag
                || arg.starts_with(&format!("{flag}="))
                || (flag.len() == 2 && arg.starts_with(flag) && arg.len() > 2)
        })
    }) {
        return Ok("uv command-line configuration/offline is authoritative".into());
    }
    if uv_args.first().is_some_and(|arg| arg == "pip")
        && requirements_have_native_options(cwd, uv_args)?
    {
        return Ok(
            "uv requirements input carries native options or unresolved context; delegated intact"
                .into(),
        );
    }
    let settings = &ctx.config.registries().python;
    let getenv = |key: &str| env.get(key).cloned().or_else(|| ambient(key));
    if getenv("UV_CONFIG_FILE").is_some()
        || getenv("UV_ENV_FILE").is_some()
        || ["UV_NO_CONFIG", "UV_NO_INDEX", "UV_OFFLINE"]
            .iter()
            .any(|key| uv_env_enabled(getenv(key).as_deref()))
    {
        return Ok("uv invocation configuration context/no-index/offline is authoritative; osdk source overrides not injected".into());
    }
    let ambient_default = ["UV_DEFAULT_INDEX", "UV_INDEX_URL"]
        .iter()
        .any(|key| getenv(key).is_some());
    let ambient_indexes = ["UV_INDEX", "UV_EXTRA_INDEX_URL"]
        .iter()
        .any(|key| getenv(key).is_some());
    let native_config = discover_python_configuration(
        cwd,
        uv_args.first().is_some_and(|arg| arg == "pip"),
        &getenv,
    )?;
    let native = native_config.present;
    let locations = native_config
        .files
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if native_config.workspace {
        return Ok(format!("uv workspace discovery delegated intact; candidate boundary={locations}; member eligibility and effective fields unknown; osdk source overrides not injected"));
    }
    let native_first =
        ctx.config.settings.precedence.package_policy("python") == SourcePrecedence::Native;
    if native_first && native {
        return Ok(format!("packages=native: native Python configuration group retained; candidate files={locations}; osdk default/index overrides not injected; exact effective values and winning fields delegated to uv"));
    }
    let injecting = (!ambient_default && settings.default.as_ref().is_some_and(|v| !v.is_empty()))
        || (!ambient_indexes && settings.indexes.as_ref().is_some_and(|v| !v.is_empty()));
    if native_config.complex && injecting {
        return Err(Error::config(format!("cannot safely overlay osdk Python indexes on complex native configuration at {locations}; use precedence.python='native' or configure indexes entirely in uv")));
    }
    let explicit = settings.default.is_some() || settings.indexes.is_some();
    if let Some(url) = settings.default.as_ref().filter(|url| !url.is_empty()) {
        if !ambient_default {
            env.insert("UV_DEFAULT_INDEX".into(), url.clone());
        }
    }
    if let Some(indexes) = settings
        .indexes
        .as_ref()
        .filter(|indexes| !indexes.is_empty())
    {
        if !ambient_indexes {
            // Named indexes and package bindings remain in native config. uv's
            // --index is higher priority than the default and is not fallback.
            let unsafe_strategy = args
                .iter()
                .enumerate()
                .filter_map(|(i, arg)| {
                    arg.strip_prefix("--index-strategy=").or_else(|| {
                        (arg == "--index-strategy")
                            .then(|| args.get(i + 1).map(String::as_str))
                            .flatten()
                    })
                })
                .any(|strategy| strategy != "first-index");
            if unsafe_strategy {
                return Err(Error::config("configured Python indexes require first-index; explicit unsafe strategy cannot be combined with osdk indexes"));
            }
            if env
                .get("UV_INDEX_STRATEGY")
                .cloned()
                .or_else(|| ambient("UV_INDEX_STRATEGY"))
                .is_some_and(|v| v != "first-index")
            {
                return Err(Error::config(
                    "configured Python indexes require UV_INDEX_STRATEGY=first-index",
                ));
            }
            env.insert("UV_INDEX".into(), indexes.join(" "));
            env.insert("UV_INDEX_STRATEGY".into(), "first-index".into());
        }
    }
    if explicit || ambient_default || ambient_indexes || native {
        return Ok(format!(
            "packages={:?}: Python default={}, indexes={}; native named indexes, package bindings and other fields remain native; effective files delegated to uv; no mirror fallback",
            ctx.config.settings.precedence.package_policy("python"),
            if ambient_default { "invocation environment" } else if settings.default.as_ref().is_some_and(|s| !s.is_empty()) { "osdk UV_DEFAULT_INDEX" } else { "native (osdk unset/cleared)" },
            if ambient_indexes { "invocation environment" } else if settings.indexes.as_ref().is_some_and(|s| !s.is_empty()) { "osdk UV_INDEX before native indexes, first-index" } else { "native (osdk unset/cleared)" },
        ));
    }
    if ctx.config.settings.offline {
        return Ok("offline; no mirror probes".into());
    }
    let candidates = crate::python_index::effective_candidates(&settings.urls);
    match crate::python_index::plan(&candidates, settings.probe_timeout_ms).await {
        crate::python_index::IndexPlan::Selected { url, .. } => {
            env.insert("UV_DEFAULT_INDEX".into(), url);
            Ok("Python mirror selected for default index only".into())
        }
        crate::python_index::IndexPlan::PassThrough { reason } => Ok(reason),
        crate::python_index::IndexPlan::Unavailable { .. } => Err(Error::config(
            "all Python mirror candidates failed; command was not started",
        )),
    }
}

fn uv_fetch(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("sync" | "lock" | "add" | "run")
    ) || (args.first().is_some_and(|arg| arg == "pip")
        && args
            .get(1)
            .is_some_and(|arg| matches!(arg.as_str(), "install" | "sync" | "compile")))
}

// Positional compile/sync inputs have their own native option grammar. Delegate
// them rather than interpreting an incomplete subset of requirements semantics.
fn requirements_have_native_options(cwd: &Path, args: &[String]) -> Result<bool> {
    if args
        .get(1)
        .is_some_and(|arg| matches!(arg.as_str(), "sync" | "compile"))
    {
        return Ok(true);
    }
    for value in requirements_arguments(args) {
        if value == "-" {
            return Ok(true);
        }
        let path = cwd.join(value);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => return Ok(true),
        };
        if text.lines().any(|line| line.trim_start().starts_with('-')) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn requirements_arguments(args: &[String]) -> Vec<&str> {
    let mut values = Vec::new();
    for (i, arg) in args.iter().take_while(|a| a.as_str() != "--").enumerate() {
        for flag in [
            "-r",
            "--requirements",
            "-c",
            "--constraint",
            "-b",
            "--build-constraint",
            "--overrides",
        ] {
            let value = if arg == flag {
                args.get(i + 1).map(String::as_str)
            } else if flag.len() == 2 {
                // uv 0.13.1 accepts all three command-line forms: `-r base.txt`,
                // `-r=base.txt`, and `-rbase.txt`. Strip the optional `=` so the
                // value is the path. Requirements-file syntax is narrower; see
                // `requirement_references_in` below.
                arg.strip_prefix(flag)
                    .filter(|v| !v.is_empty())
                    .map(|v| v.strip_prefix('=').unwrap_or(v))
            } else {
                arg.strip_prefix(&format!("{flag}="))
            };
            if let Some(value) = value {
                values.push(value);
            }
        }
    }
    values
}
// False-like uv booleans are not an explicit request to disable configuration
// or networking. Unknown values remain uv's own validation responsibility.
fn uv_env_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off" | ""
        )
    })
}
fn uv_command_args(args: &[String]) -> &[String] {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if !arg.starts_with('-') {
            return &args[i..];
        }
        if matches!(
            arg.as_str(),
            "--directory"
                | "-C"
                | "--project"
                | "--config-file"
                | "--cache-dir"
                | "--color"
                | "--python"
                | "--index-strategy"
        ) {
            i += 2;
        } else {
            i += 1;
        }
    }
    &[]
}
#[derive(Default)]
struct PythonConfiguration {
    present: bool,
    complex: bool,
    workspace: bool,
    files: Vec<std::path::PathBuf>,
}
fn discover_python_configuration(
    cwd: &Path,
    pip: bool,
    getenv: &impl Fn(&str) -> Option<String>,
) -> Result<PythonConfiguration> {
    let mut result = PythonConfiguration::default();
    for key in [
        "UV_DEFAULT_INDEX",
        "UV_INDEX_URL",
        "UV_INDEX",
        "UV_EXTRA_INDEX_URL",
        "UV_FIND_LINKS",
        "UV_INDEX_STRATEGY",
    ] {
        result.present |= getenv(key).is_some();
    }
    // Workspace membership/exclusion/globs and package discovery belong to uv.
    // Detect a possible workspace before reading member config; do not reject a
    // member's ignored settings or pretend to know its effective field sources.
    for dir in cwd.ancestors() {
        let path = dir.join("pyproject.toml");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(value) = toml::from_str::<toml::Value>(&text) {
                if value
                    .get("tool")
                    .and_then(|t| t.get("uv"))
                    .and_then(|u| u.get("workspace"))
                    .is_some()
                {
                    result.present = true;
                    result.workspace = true;
                    result.files.push(path);
                    return Ok(result);
                }
            }
        }
    }
    for dir in cwd.ancestors() {
        let uv = dir.join("uv.toml");
        let py = dir.join("pyproject.toml");
        // uv.toml takes precedence over the sibling tool.uv table.
        if uv.is_file() {
            inspect_python_config(&uv, false, pip, &mut result)?;
            break;
        }
        if py.is_file() && inspect_python_config(&py, true, pip, &mut result)? {
            break;
        }
    }
    #[cfg(not(windows))]
    let user = getenv("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| getenv("HOME").map(|h| Path::new(&h).join(".config")));
    #[cfg(windows)]
    let user = getenv("APPDATA").map(std::path::PathBuf::from);
    if let Some(base) = user {
        let path = base.join("uv/uv.toml");
        if path.is_file() {
            inspect_python_config(&path, false, pip, &mut result)?;
        }
    }
    #[cfg(not(windows))]
    let system = getenv("XDG_CONFIG_DIRS")
        .map(|s| std::env::split_paths(&s).collect::<Vec<_>>())
        .unwrap_or_else(|| vec!["/etc/xdg".into()]);
    #[cfg(windows)]
    let system = getenv("PROGRAMDATA")
        .map(|s| vec![std::path::PathBuf::from(s)])
        .unwrap_or_default();
    #[cfg(not(windows))]
    let system = system
        .into_iter()
        .chain([std::path::PathBuf::from("/etc")])
        .collect::<Vec<_>>();
    for base in system {
        let path = base.join("uv/uv.toml");
        if path.is_file() {
            inspect_python_config(&path, false, pip, &mut result)?;
            break;
        }
    }
    // Requirements files are invocation inputs, not automatic configuration.
    // Requirements containing native options are delegated before discovery.
    Ok(result)
}
fn inspect_python_config(
    path: &Path,
    pyproject: bool,
    pip: bool,
    result: &mut PythonConfiguration,
) -> Result<bool> {
    let text = std::fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
    let value: toml::Value = toml::from_str(&text).map_err(|_| {
        Error::config(format!(
            "invalid eligible Python TOML configuration: {}",
            path.display()
        ))
    })?;
    let config = if pyproject {
        let Some(v) = value.get("tool").and_then(|t| t.get("uv")) else {
            return Ok(false);
        };
        v
    } else {
        &value
    };
    result.present = true;
    result.files.push(path.into());
    // Array merging, named bindings, auth, TLS and discovery settings cannot
    // safely be synthesized into an osdk per-field override.
    let simple = ["index-url", "extra-index-url", "index-strategy", "pip"];
    if let Some(table) = config.as_table() {
        result.complex |= table.keys().any(|k| !simple.contains(&k.as_str()));
        if pip {
            if let Some(table) = table.get("pip").and_then(toml::Value::as_table) {
                result.complex |= table.keys().any(|k| !simple.contains(&k.as_str()));
            }
        }
    } else {
        result.complex = true;
    }
    Ok(true)
}
#[cfg(test)]
fn python_native_configuration(
    cwd: &Path,
    pip: bool,
    getenv: impl Fn(&str) -> Option<String>,
) -> Result<bool> {
    Ok(discover_python_configuration(cwd, pip, &getenv)?.present)
}

/// Potential native input paths, including missing files so creation/removal
/// changes the fingerprint. Contents are hashed, never included in diagnostics.
pub fn native_files(
    cwd: &Path,
    program: &str,
    getenv: &impl Fn(&str) -> Option<String>,
) -> Vec<std::path::PathBuf> {
    let program = adapter_program(program);
    let names: &[&str] = match program {
        "uv" => &["uv.toml", "pyproject.toml"],
        "cargo" => &[".cargo/config", ".cargo/config.toml"],
        "go" => &["go.env"],
        _ => &[
            ".npmrc",
            ".yarnrc",
            ".yarnrc.yml",
            "bunfig.toml",
            ".bunfig.toml",
            "pnpm-workspace.yaml",
        ],
    };
    let mut paths: Vec<_> = cwd
        .ancestors()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .collect();
    for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "APPDATA"] {
        if let Some(home) = getenv(key) {
            paths.extend(names.iter().map(|name| Path::new(&home).join(name)));
            if program == "go" {
                paths.push(Path::new(&home).join("go/env"));
            }
            if program == "uv" {
                paths.push(Path::new(&home).join(".config/uv/uv.toml"));
                paths.push(Path::new(&home).join("uv/uv.toml"));
            }
        }
    }
    if let Some(files) = getenv("UV_ENV_FILE") {
        let direct = Path::new(&files);
        if direct.is_file() {
            paths.push(direct.to_path_buf());
        } else {
            paths.extend(files.split_whitespace().map(|p| cwd.join(p)));
        }
    }
    for key in [
        "NPM_CONFIG_USERCONFIG",
        "npm_config_userconfig",
        "NPM_CONFIG_GLOBALCONFIG",
        "npm_config_globalconfig",
        "UV_CONFIG_FILE",
        "GOENV",
    ] {
        if let Some(path) = getenv(key) {
            paths.push(path.into());
        }
    }
    for dir in cwd.ancestors() {
        for name in [
            ".nvmrc",
            ".node-version",
            ".python-version",
            ".tool-versions",
            "rust-toolchain.toml",
            "rust-toolchain",
            "go.mod",
            "package.json",
        ] {
            paths.push(dir.join(name));
        }
    }
    for key in [
        "CARGO_HOME",
        "NPM_CONFIG_PREFIX",
        "npm_config_prefix",
        "PREFIX",
    ] {
        if let Some(base) = getenv(key) {
            for suffix in ["config", "config.toml", "etc/npmrc"] {
                paths.push(Path::new(&base).join(suffix));
            }
        }
    }
    for key in ["HOME", "USERPROFILE"] {
        if let Some(base) = getenv(key) {
            for suffix in [
                ".netrc",
                "_netrc",
                ".config/go/env",
                "Library/Application Support/go/env",
                "AppData/Roaming/go/env",
                ".cargo/config",
                ".cargo/config.toml",
                ".config/bun/bunfig.toml",
            ] {
                paths.push(Path::new(&base).join(suffix));
            }
        }
    }
    if program == "uv" {
        #[cfg(not(windows))]
        {
            paths.push("/etc/uv/uv.toml".into());
            if getenv("XDG_CONFIG_DIRS").is_none() {
                paths.push("/etc/xdg/uv/uv.toml".into());
            }
        }
        if let Some(base) = getenv("PROGRAMDATA") {
            paths.push(Path::new(&base).join("uv/uv.toml"));
        }
        if let Some(bases) = getenv("XDG_CONFIG_DIRS") {
            paths.extend(std::env::split_paths(&bases).map(|base| base.join("uv/uv.toml")));
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// Explicit invocation inputs for freshness: the files named on the command
/// line plus the local files those requirements/constraint files reference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InvocationInputs {
    pub files: Vec<PathBuf>,
    /// `Some(reason)` when the reference closure could not be followed to the
    /// end. Freshness then cannot be established, so callers must treat the
    /// provider as stale rather than hashing an incomplete set.
    pub incomplete: Option<String>,
}

/// Cap on cumulative requirements-file tracking, including the command-line
/// entry files. uv gives every command-line entry its own visited sets and
/// keeps requirements and constraints in separate sets, so a file reachable
/// from two entries or from both categories is read and counted again. This
/// bounds total tracking work, not the number of distinct files; exceeding it
/// makes the result incomplete rather than silently truncating it.
const MAX_REFERENCE_CLOSURE_FILES: usize = 64;

/// Explicit invocation files supplement the broad fingerprint inventory. This
/// does not assign precedence or parse their contents for execution.
///
/// uv reads more than the files named on its command line: a requirements or
/// constraint file can pull in others with `-r`/`-c`, resolved relative to the
/// file that names them. Those are hashed too. Without this, editing only a
/// nested file left the run looking fresh and skipped the install, so the old
/// environment stayed in place behind a success exit code.
///
/// References that cannot be followed locally (standard input, remote URLs,
/// `${VAR}` paths) are reported as incomplete instead of guessed at. Missing
/// files stay in the set: the fingerprint's zero-byte marker makes their later
/// appearance stale.
pub fn invocation_files(cwd: &Path, program: &str, args: &[String]) -> InvocationInputs {
    let program = adapter_program(program);
    let mut paths = Vec::new();
    let args = &args[..args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len())];
    let option = |i: usize, flag: &str| {
        let arg = &args[i];
        arg.strip_prefix(&format!("{flag}="))
            .or_else(|| {
                (flag == "-C")
                    .then(|| arg.strip_prefix(flag).filter(|v| !v.is_empty()))
                    .flatten()
            })
            .or_else(|| {
                (arg == flag)
                    .then(|| args.get(i + 1).map(String::as_str))
                    .flatten()
            })
    };
    let directory =
        (0..args.len()).find_map(|i| option(i, "--directory").or_else(|| option(i, "-C")));
    let effective_cwd = directory.map_or_else(|| cwd.to_path_buf(), |value| cwd.join(value));
    for i in 0..args.len() {
        for flag in [
            "--config-file",
            "--env-file",
            "--project",
            "--directory",
            "-C",
        ] {
            if let Some(value) = option(i, flag) {
                let path = if matches!(flag, "--directory" | "-C") {
                    cwd.join(value)
                } else {
                    effective_cwd.join(value)
                };
                if matches!(flag, "--project" | "--directory" | "-C") {
                    paths.extend(native_files(&path, program, &|_| None));
                } else {
                    paths.push(path);
                }
            }
        }
    }
    let mut incomplete = None;
    if program == "uv" {
        let mut tracked_files = 0;
        for value in requirements_arguments(args) {
            // uv creates a fresh parser (and fresh visited sets) for every
            // command-line requirements/constraints input. Every parser starts
            // in requirements mode; only a `-c` inside the file switches the
            // recursive traversal to the constraint visited set.
            let mut traversal = RequirementsTraversal {
                seen: RequirementsVisited::default(),
                paths: &mut paths,
                incomplete: &mut incomplete,
                tracked_files: &mut tracked_files,
            };
            traversal.track_reference(
                &effective_cwd,
                value,
                RequirementsReferenceKind::Requirement,
                false,
            );
        }
    }
    InvocationInputs {
        files: paths,
        incomplete,
    }
}

struct RequirementsTraversal<'a> {
    seen: RequirementsVisited,
    paths: &'a mut Vec<PathBuf>,
    incomplete: &'a mut Option<String>,
    tracked_files: &'a mut usize,
}

impl RequirementsTraversal<'_> {
    /// Add one `-r`/`-c` value to the closure, or record why it cannot be followed.
    fn track_reference(
        &mut self,
        base: &Path,
        value: &str,
        kind: RequirementsReferenceKind,
        deduplicate: bool,
    ) {
        // Keep the path uv will actually open. Lexically rewriting `..`
        // before I/O changes filesystem resolution when an earlier
        // component is a symlink. uv normalizes only its visited key, not
        // the path it reads or the parent used for nested references.
        let resolved = match classify_reference(value) {
            ReferenceKind::Local => base.join(value),
            // A `file:` URI already names an absolute local path; joining it
            // onto the containing file's directory would invent `file:/...`
            // under the project, a path that never exists.
            ReferenceKind::LocalUri(path) => path,
            ReferenceKind::Unresolvable(reason) => {
                self.incomplete.get_or_insert(reason);
                return;
            }
        };
        let identity = normalize_lexically(&resolved);
        // uv applies its visited set to recursive includes, but not to the
        // command-line entry file. This lets a nested symlink/`..` path
        // with the same lexical key still resolve to a different file.
        if deduplicate && !self.seen.for_kind(kind).insert(identity) {
            return;
        }
        if *self.tracked_files >= MAX_REFERENCE_CLOSURE_FILES {
            self.incomplete.get_or_insert_with(|| {
                format!(
                    "requirements reference closure exceeds {MAX_REFERENCE_CLOSURE_FILES} tracked \
                     file visits (command-line entries and repeated files count each time)"
                )
            });
            return;
        }
        *self.tracked_files += 1;
        self.paths.push(resolved.clone());
        let text = match std::fs::read_to_string(&resolved) {
            Ok(text) => text,
            // Missing is not incomplete: the path stays in the fingerprint
            // with the zero-byte marker, so creating it later is stale.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            // Unreadable is different. Hashing it would turn every deps
            // command into an I/O error, so drop the path and mark the
            // closure incomplete: stale, but still runnable.
            Err(_) => {
                self.paths.retain(|path| path != &resolved);
                self.incomplete.get_or_insert_with(|| {
                    format!(
                        "referenced requirements file could not be read: {}",
                        resolved.display()
                    )
                });
                return;
            }
        };
        let child_base = resolved.parent().unwrap_or(base);
        // uv follows includes immediately. A breadth-first walk can mark a
        // later sibling seen before an earlier branch reaches a symlinked
        // path with the same lexical key, and then hash the wrong file.
        for child in requirement_references_in(&text) {
            let child_kind = match kind {
                RequirementsReferenceKind::Constraint => RequirementsReferenceKind::Constraint,
                RequirementsReferenceKind::Requirement => child.kind,
            };
            self.track_reference(child_base, &child.value, child_kind, true);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequirementsReferenceKind {
    Requirement,
    Constraint,
}

#[derive(Default)]
struct RequirementsVisited {
    requirements: HashSet<PathBuf>,
    constraints: HashSet<PathBuf>,
}

impl RequirementsVisited {
    fn for_kind(&mut self, kind: RequirementsReferenceKind) -> &mut HashSet<PathBuf> {
        match kind {
            RequirementsReferenceKind::Requirement => &mut self.requirements,
            RequirementsReferenceKind::Constraint => &mut self.constraints,
        }
    }
}

enum ReferenceKind {
    /// A path spelled directly, resolved relative to the file that names it.
    Local,
    /// A `file:` URI already resolved to an absolute local path.
    LocalUri(PathBuf),
    /// A reference that cannot be resolved without network, interpolation, or
    /// consuming the installer's standard input.
    Unresolvable(String),
}

fn classify_reference(value: &str) -> ReferenceKind {
    if value == "-" {
        return ReferenceKind::Unresolvable(
            "a referenced requirements file comes from standard input; its contents cannot be \
             tracked before execution"
                .into(),
        );
    }
    if let Some(rest) = value
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("file:"))
        .map(|_| &value[5..])
    {
        return classify_file_uri(rest);
    }
    if value.contains("://") {
        return ReferenceKind::Unresolvable(
            "a referenced requirements file is remote; its contents cannot be tracked offline"
                .into(),
        );
    }
    if value.contains('$') {
        return ReferenceKind::Unresolvable(
            "a referenced requirements file path uses environment interpolation; \
             it cannot be resolved without guessing"
                .into(),
        );
    }
    ReferenceKind::Local
}

/// Map a `file:` URI to the local path uv will read.
///
/// uv parses these as URLs, not paths: a `file://host/...` with a host other
/// than empty/`localhost` is rejected outright, `%XX` escapes are decoded, and
/// a relative `file:base.txt` is anchored at the URL root (`/base.txt`), not at
/// the containing requirements file. Joining the raw URI onto the containing
/// directory instead produced a `file:/...` path that never exists, so the real
/// file's contents never entered the fingerprint.
///
/// Only the absolute, local-host form is followed here. A relative or
/// non-local URI is reported as incomplete rather than guessed at, which keeps
/// freshness conservative (stale) without pretending to know the platform root.
fn classify_file_uri(rest: &str) -> ReferenceKind {
    let path = if let Some(after) = rest.strip_prefix("//") {
        let (authority, path) = after
            .find('/')
            .map_or((after, ""), |index| (&after[..index], &after[index..]));
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return ReferenceKind::Unresolvable(format!(
                "a referenced requirements file URL names non-local host `{authority}`; \
                 its contents cannot be tracked"
            ));
        }
        if path.is_empty() {
            "/"
        } else {
            path
        }
    } else {
        rest
    };
    if path.is_empty() {
        return ReferenceKind::Unresolvable(
            "a referenced requirements file URL names no file; its contents cannot be tracked"
                .into(),
        );
    }
    if !path.starts_with('/') {
        return ReferenceKind::Unresolvable(
            "a referenced requirements file URL is relative; uv anchors it at the URL root, \
             which cannot be mapped to a local path"
                .into(),
        );
    }
    let decoded =
        match percent_decode(path).and_then(|bytes| String::from_utf8(bytes).ok()) {
            Some(decoded) => decoded,
            None => return ReferenceKind::Unresolvable(
                "a referenced requirements file URL is not valid UTF-8 after percent-decoding; \
                 its contents cannot be tracked"
                    .into(),
            ),
        };
    ReferenceKind::LocalUri(file_uri_local_path(decoded))
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            decoded.push(hex_value(high)? << 4 | hex_value(low)?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(decoded)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A URL path is always `/`-separated and, on Windows, keeps a leading slash
/// before the drive letter (`/C:/dir`). `url::Url::to_file_path` strips that
/// slash; do the same so the hashed path matches what uv opens.
fn file_uri_local_path(path: String) -> PathBuf {
    #[cfg(windows)]
    {
        let stripped = path.strip_prefix('/').filter(|rest| {
            let mut chars = rest.chars();
            matches!((chars.next(), chars.next()), (Some(letter), Some(':')) if letter.is_ascii_alphabetic())
        });
        if let Some(rest) = stripped {
            return PathBuf::from(rest);
        }
    }
    PathBuf::from(path)
}

/// Lexical `.`/`..` normalization, without touching the filesystem. A path is
/// not required to exist to be tracked: a missing file still contributes its
/// zero-byte marker to the fingerprint.
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !normalized.has_root() {
                    normalized.push("..");
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// `-r`/`-c` references inside a requirements file.
///
/// Only these two option names are followed. Other native options (`-e`,
/// `--index-url`, `--find-links`, `--hash`, …) do not name another requirements
/// file, so they are left alone. Values are resolved relative to the file that
/// names them, which is what uv does (measured with 0.13.1).
struct RequirementsReference {
    kind: RequirementsReferenceKind,
    value: String,
}

fn requirement_references_in(text: &str) -> Vec<RequirementsReference> {
    // uv accepts a UTF-8 BOM at the start of a requirements file and treats
    // bare CR as a line ending. Normalize only the text framing here; paths
    // keep their original spelling for filesystem resolution below.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.lines().collect();
    let mut values = Vec::new();
    let mut line_index = 0;
    while line_index < lines.len() {
        let line = lines[line_index].trim_start();
        let Some((mut raw, kind, may_continue)) = [
            ("--requirement", RequirementsReferenceKind::Requirement),
            ("--constraint", RequirementsReferenceKind::Constraint),
            ("-r", RequirementsReferenceKind::Requirement),
            ("-c", RequirementsReferenceKind::Constraint),
        ]
        .iter()
        .find_map(|(option, kind)| {
            let rest = line.strip_prefix(option)?;
            if let Some(value) = rest.strip_prefix('=') {
                return Some((value, *kind, false));
            }
            if rest.is_empty() {
                return Some((rest, *kind, true));
            }
            rest.chars()
                .next()
                .is_some_and(char::is_whitespace)
                .then(|| {
                    let value = rest.trim_start();
                    (value, *kind, value.is_empty())
                })
        }) else {
            line_index += 1;
            continue;
        };
        // uv treats the entire rest of an option line as its value instead of
        // splitting on whitespace. It strips comments first, then applies its
        // POSIX-like unquoting; malformed quoting falls back to the raw value.
        // Its value parser also accepts newlines as separating whitespace, so
        // a bare `-r`/`-c` takes the next non-empty physical line as its value.
        raw = raw
            .split_once('#')
            .map_or(raw, |(value, _)| value)
            .trim_end();
        while raw.is_empty() && may_continue && line_index + 1 < lines.len() {
            line_index += 1;
            raw = lines[line_index].trim_start();
            if raw.is_empty() {
                continue;
            }
            raw = raw
                .split_once('#')
                .map_or(raw, |(value, _)| value)
                .trim_end();
            break;
        }
        values.push(RequirementsReference {
            kind,
            value: unquote_requirement_value(raw).unwrap_or_else(|| raw.to_string()),
        });
        line_index += 1;
    }
    values
}

/// Apply the subset of POSIX shell unquoting used by uv's requirements parser.
/// An unclosed quote returns `None`, which makes the caller preserve uv's raw
/// fallback. A trailing unquoted backslash is discarded.
fn unquote_requirement_value(raw: &str) -> Option<String> {
    let mut value = String::new();
    let mut quote: Option<char> = None;
    let mut characters = raw.chars();
    while let Some(character) = characters.next() {
        match (quote, character) {
            (None, '\'' | '"') => quote = Some(character),
            (Some(active), current) if current == active => quote = None,
            (Some('\''), current) => value.push(current),
            (None, '\\') => {
                if let Some(escaped) = characters.next() {
                    value.push(escaped);
                }
            }
            (Some('"'), '\\') => match characters.next() {
                Some(escaped @ ('"' | '\\' | '$' | '`')) => value.push(escaped),
                Some('\n') => {}
                Some(escaped) => {
                    value.push('\\');
                    value.push(escaped);
                }
                None => value.push('\\'),
            },
            (_, current) => value.push(current),
        }
    }
    quote.is_none().then_some(value)
}

pub fn validate_override(provider: &str, registries: &mut RegistriesConfig) -> Result<()> {
    registries.validate()?;
    let blank = RegistriesConfig::default();
    let valid = match provider {
        "npm" | "pnpm" | "yarn" | "bun" => {
            registries.python == blank.python && registries.go == blank.go
        }
        "uv" | "pip-requirements" => registries.npm == blank.npm && registries.go == blank.go,
        "go" => registries.npm == blank.npm && registries.python == blank.python,
        _ => false,
    };
    if !valid {
        return Err(Error::config(
            "unsupported package-source fields for deps provider; use its native configuration",
        ));
    }
    Ok(())
}

/// Hash execution material separately from display. Never expose raw environment
/// or native file contents in explain output or osdk.lock.
pub fn fingerprint(
    cwd: &Path,
    program: &str,
    execution: &str,
    extra_paths: &[std::path::PathBuf],
) -> Result<String> {
    let mut hash = blake3::Hasher::new();
    hash.update(execution.as_bytes());
    let mut environment: Vec<_> = std::env::vars()
        .filter(|(key, _)| {
            let key = key.to_ascii_uppercase();
            [
                "UV_", "PIP_", "NPM_", "PNPM_", "YARN_", "BUN_", "CARGO_", "GO", "XDG_",
            ]
            .iter()
            .any(|prefix| key.starts_with(prefix))
        })
        .collect();
    environment.sort();
    for (key, value) in environment {
        hash.update(key.as_bytes());
        hash.update(&[0]);
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
    let mut paths = native_files(cwd, program, &|key| std::env::var(key).ok());
    paths.extend_from_slice(extra_paths);
    paths.sort();
    paths.dedup();
    for path in paths {
        hash.update(path.to_string_lossy().as_bytes());
        match std::fs::read(&path) {
            Ok(bytes) => {
                hash.update(&[1]);
                hash.update(&bytes);
                // Native ${NAME}, ${NAME:-fallback} and $NAME interpolation
                // can source auth from names outside standard manager prefixes.
                for reference in String::from_utf8_lossy(&bytes).split('$').skip(1) {
                    let reference = reference.strip_prefix('{').unwrap_or(reference);
                    let name: String = reference
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        hash.update(name.as_bytes());
                        if let Some(value) = std::env::var_os(&name) {
                            hash.update(value.to_string_lossy().as_bytes());
                        }
                        hash.update(&[0]);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                hash.update(&[0]);
            }
            Err(e) => return Err(Error::io(path, e)),
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}

/// URLs may contain credentials in userinfo, query, fragment or even path.
/// Diagnostic values are deliberately opaque; native processes get originals.
pub fn display_value(value: &str) -> String {
    if value.contains("://")
        || value.to_ascii_lowercase().contains("token")
        || value.to_ascii_lowercase().contains("password")
    {
        "[redacted]".into()
    } else {
        value.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Source-plan fixtures own all invocation inputs; host CA/proxy settings
    // must not turn an expected probe failure into native pass-through.
    async fn apply(
        ctx: &Ctx,
        cwd: &Path,
        program: &str,
        yarn_version: Option<&str>,
        args: &[String],
        env: &mut BTreeMap<String, String>,
    ) -> Result<String> {
        super::apply_with_environment(ctx, cwd, program, yarn_version, args, env, &|_| None).await
    }

    pub(super) fn context(root: &Path) -> Ctx {
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" | "OSDK_CACHE_DIR" | "OSDK_CONFIG_DIR" | "OSDK_STORE_DIR"
            | "OSDK_INSTALL_DIR" => Some(root.join(key).display().to_string()),
            _ => None,
        })
        .unwrap();
        let mut config = crate::config::Config::default();
        config.settings.precedence.packages = SourcePrecedence::Osdk;
        Ctx {
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            dirs,
            config,
            platform: crate::platform::Platform::current(),
            client: reqwest::Client::new(),
            show_progress: false,
        }
    }
    #[tokio::test]
    async fn all_node_adapters_share_default_resolution_and_preserve_native_scopes_auth() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        let native = "@team:registry=https://private.example/\n//private.example/:_authToken=sentinel-secret\nregistry=https://native.example/\n";
        std::fs::write(temp.path().join(".npmrc"), native).unwrap();
        ctx.config.sources.registries.npm.default = Some("https://osdk.example/".into());
        for (program, version, key) in [
            ("npm", None, "npm_config_registry"),
            ("pnpm", None, "pnpm_config_registry"),
            ("yarn", Some("1.22.22"), "YARN_REGISTRY"),
            ("yarn", Some("4.10.3"), "YARN_NPM_REGISTRY_SERVER"),
            ("bun", None, "BUN_CONFIG_REGISTRY"),
        ] {
            let mut env = BTreeMap::new();
            let evidence = apply(
                &ctx,
                temp.path(),
                program,
                version,
                &["install".into()],
                &mut env,
            )
            .await
            .unwrap();
            assert_eq!(env[key], "https://osdk.example/");
            assert_eq!(env.len(), if program == "pnpm" { 2 } else { 1 });
            if program == "pnpm" {
                assert_eq!(env["npm_config_registry"], "https://osdk.example/");
            }
            assert!(!evidence.contains("sentinel-secret"));
        }
        assert_eq!(
            std::fs::read_to_string(temp.path().join(".npmrc")).unwrap(),
            native
        );
        ctx.config.settings.precedence.packages = SourcePrecedence::Native;
        let mut env = BTreeMap::new();
        let reason = apply(
            &ctx,
            temp.path(),
            "npm",
            None,
            &["install".into()],
            &mut env,
        )
        .await
        .unwrap();
        assert!(env.is_empty());
        assert!(reason.contains("native"));
    }
    #[tokio::test]
    async fn invocation_registry_and_auth_values_are_preserved_not_probed() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.sources.registries.npm.default = Some("https://osdk.example/".into());
        let mut env = BTreeMap::from([(
            "npm_config_registry".into(),
            "https://user:secret@private.example/token".into(),
        )]);
        let before = env.clone();
        let reason = apply(
            &ctx,
            temp.path(),
            "npm",
            None,
            &["install".into()],
            &mut env,
        )
        .await
        .unwrap();
        assert_eq!(env, before);
        assert!(!reason.contains("secret"));
        let mut env = BTreeMap::new();
        apply(
            &ctx,
            temp.path(),
            "npm",
            None,
            &["install".into(), "--registry=https://cli.example/".into()],
            &mut env,
        )
        .await
        .unwrap();
        assert!(env.is_empty());
    }
    #[tokio::test]
    async fn both_python_providers_use_default_and_ordered_indexes_not_mirror_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.sources.registries.python.default =
            Some("https://default.example/simple/".into());
        ctx.config.sources.registries.python.indexes = Some(vec![
            "https://private.example/simple/".into(),
            "https://second.example/simple/".into(),
        ]);
        let native = "[[tool.uv.index]]\nname='corp'\nurl='https://corp.example/simple/'\nexplicit=true\n[tool.uv.sources]\ninternal={index='corp'}\n";
        std::fs::write(temp.path().join("pyproject.toml"), native).unwrap();
        let mut env = BTreeMap::from([("UV_INDEX_CORP_PASSWORD".into(), "secret".into())]);
        let before = env.clone();
        let error = apply(&ctx, temp.path(), "uv", None, &["sync".into()], &mut env)
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("secret"));
        assert_eq!(env, before);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("pyproject.toml")).unwrap(),
            native
        );
        ctx.config.settings.precedence.packages = SourcePrecedence::Native;
        let mut env = BTreeMap::new();
        apply(&ctx, temp.path(), "uv", None, &["sync".into()], &mut env)
            .await
            .unwrap();
        assert!(env.is_empty());
    }
    #[tokio::test]
    async fn clear_means_no_osdk_injection_and_unsafe_strategy_is_not_silently_changed() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.sources.registries.python.default = Some(String::new());
        ctx.config.sources.registries.python.indexes = Some(vec![]);
        let mut env = BTreeMap::new();
        apply(&ctx, temp.path(), "uv", None, &["sync".into()], &mut env)
            .await
            .unwrap();
        assert!(env.is_empty());
        ctx.config.sources.registries.python.indexes =
            Some(vec!["https://private.example/simple/".into()]);
        env.insert("UV_INDEX_STRATEGY".into(), "unsafe-best-match".into());
        assert!(
            apply(&ctx, temp.path(), "uv", None, &["sync".into()], &mut env)
                .await
                .is_err()
        );
    }
    #[test]
    fn python_detection_ignores_unrelated_freshness_inputs() {
        let temp = tempfile::tempdir().unwrap();
        for name in [
            ".python-version",
            ".nvmrc",
            "package.json",
            "rust-toolchain.toml",
        ] {
            std::fs::write(temp.path().join(name), "not uv TOML").unwrap();
        }
        assert!(!python_native_configuration(temp.path(), false, |_| None).unwrap());
        std::fs::write(
            temp.path().join("requirements.txt"),
            "--index-url https://native.example/simple/\n",
        )
        .unwrap();
        assert!(!python_native_configuration(temp.path(), false, |_| None).unwrap());
        assert!(!python_native_configuration(temp.path(), true, |_| None).unwrap());
        std::fs::write(temp.path().join("uv.toml"), "invalid TOML!").unwrap();
        assert!(python_native_configuration(temp.path(), false, |_| None).is_err());
    }

    #[tokio::test]
    async fn python_invocation_context_and_offline_environment_preserve_native_execution() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.sources.registries.python.default = Some("https://osdk.example/simple/".into());
        ctx.config.sources.registries.python.indexes =
            Some(vec!["https://extra.example/simple/".into()]);
        // Context overrides must bypass parsing the current project's configuration.
        std::fs::write(temp.path().join("uv.toml"), "invalid TOML!").unwrap();
        for (key, value) in [
            ("UV_CONFIG_FILE", "alternate.toml"),
            ("UV_NO_CONFIG", "1"),
            ("UV_NO_INDEX", "1"),
            ("UV_OFFLINE", "1"),
        ] {
            let mut env = BTreeMap::from([(key.into(), value.into())]);
            let before = env.clone();
            let evidence = apply(&ctx, temp.path(), "uv", None, &["sync".into()], &mut env)
                .await
                .unwrap();
            assert_eq!(env, before);
            assert!(evidence.contains("authoritative"));
        }
    }

    #[tokio::test]
    async fn python_explicit_first_index_is_accepted_but_unsafe_strategies_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.sources.registries.python.indexes =
            Some(vec!["https://extra.example/simple/".into()]);
        for flags in [
            vec!["--index-strategy", "first-index"],
            vec!["--index-strategy=first-index"],
        ] {
            let args = std::iter::once("sync")
                .chain(flags)
                .map(String::from)
                .collect::<Vec<_>>();
            let mut env = BTreeMap::new();
            apply(&ctx, temp.path(), "uv", None, &args, &mut env)
                .await
                .unwrap();
            assert_eq!(env["UV_INDEX_STRATEGY"], "first-index");
        }
        for flags in [
            vec!["--index-strategy", "unsafe-best-match"],
            vec!["--index-strategy=unsafe-first-match"],
            vec![
                "--index-strategy=first-index",
                "--index-strategy=unsafe-best-match",
            ],
        ] {
            let args = std::iter::once("sync")
                .chain(flags)
                .map(String::from)
                .collect::<Vec<_>>();
            assert!(
                apply(&ctx, temp.path(), "uv", None, &args, &mut BTreeMap::new())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn offline_never_probes_and_all_source_failure_stops_before_execution() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        // Known closed port; HTTPS transport fails before any package manager starts.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        drop(listener);
        ctx.config.sources.registries.npm.urls = vec![url];
        // Long enough to observe the refusal: Windows takes about two seconds
        // to refuse a closed loopback port, and a probe that merely times out
        // is still tried (a slow registry is not a broken one).
        ctx.config.sources.registries.npm.probe_timeout_ms = 10_000;
        // The real environment and the directories above the fixture can hold
        // the developer's own npm configuration, which would turn the
        // all-sources-failed path into a native pass-through.
        crate::package_registry::confine_ancestor_scan(temp.path());
        let home = temp.path().join("home").display().to_string();
        let ambient = |key: &str| (key == "HOME").then(|| home.clone());
        let mut env = BTreeMap::new();
        ctx.config.settings.offline = true;
        apply_with_environment(
            &ctx,
            temp.path(),
            "npm",
            None,
            &["install".into()],
            &mut env,
            &ambient,
        )
        .await
        .unwrap();
        assert!(env.is_empty());
        ctx.config.settings.offline = false;
        let error = apply_with_environment(
            &ctx,
            temp.path(),
            "npm",
            None,
            &["install".into()],
            &mut env,
            &ambient,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("command was not started"));
        assert!(env.is_empty());
    }
    #[test]
    fn native_changes_and_secret_rotation_affect_only_opaque_fingerprints() {
        let temp = tempfile::tempdir().unwrap();
        let first = fingerprint(temp.path(), "npm", "TOKEN=first-secret", &[]).unwrap();
        let changed = fingerprint(temp.path(), "npm", "TOKEN=second-secret", &[]).unwrap();
        assert_ne!(first, changed);
        assert!(!first.contains("secret"));
        let path = temp.path().join(".npmrc");
        std::fs::write(
            &path,
            "registry=https://one.example/\n_authToken=third-secret",
        )
        .unwrap();
        let added = fingerprint(temp.path(), "npm", "TOKEN=first-secret", &[]).unwrap();
        assert_ne!(first, added);
        std::fs::write(&path, "registry=https://two.example/").unwrap();
        assert_ne!(
            added,
            fingerprint(temp.path(), "npm", "TOKEN=first-secret", &[]).unwrap()
        );
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            first,
            fingerprint(temp.path(), "npm", "TOKEN=first-secret", &[]).unwrap()
        );
    }
    /// A custom `run` may spell its program with a path or a Windows launcher
    /// suffix, and `apply` adapts `uv.exe sync` as uv. Freshness must then hash
    /// uv's native files, not npm's, or an edited `uv.toml` leaves a run that
    /// just injected a uv index looking fresh. Both separators are checked on
    /// every platform: a `run` line is committed and read anywhere.
    #[test]
    fn fingerprint_inventory_uses_the_program_name_the_adapter_uses() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("uv.toml");
        for program in ["uv", "uv.exe", "/opt/tools/uv", r"C:\tools\uv.exe"] {
            let _ = std::fs::remove_file(&config);
            let before = fingerprint(temp.path(), program, "sync", &[]).unwrap();
            std::fs::write(&config, "index-url = \"https://index.example/simple\"\n").unwrap();
            assert_ne!(
                before,
                fingerprint(temp.path(), program, "sync", &[]).unwrap(),
                "{program}"
            );
        }
        let args: Vec<String> = ["pip", "install", "-r", "requirements.txt"]
            .map(String::from)
            .to_vec();
        let uv = invocation_files(temp.path(), "uv", &args).files;
        assert!(
            uv.iter().any(|path| path.ends_with("requirements.txt")),
            "{uv:?}"
        );
        for program in ["uv.exe", "/opt/tools/uv", r"C:\tools\uv.exe"] {
            assert_eq!(
                invocation_files(temp.path(), program, &args).files,
                uv,
                "{program}"
            );
        }
    }
    #[test]
    fn managed_config_creation_and_changes_invalidate_freshness() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("managed-node/etc/npmrc");
        let paths = vec![path.clone()];
        let before = fingerprint(temp.path(), "npm", "install", &paths).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "registry=https://configured.example/").unwrap();
        assert_ne!(
            before,
            fingerprint(temp.path(), "npm", "install", &paths).unwrap()
        );
    }

    #[test]
    fn unknown_and_unsupported_fields_fail_without_legacy_aliases() {
        for text in [
            "[cargo]\nindex='https://example/'",
            "[deno]\nregistry='https://example/'",
            "[npm]\nscopes={corp='https://example/'}",
        ] {
            assert!(toml::from_str::<RegistriesConfig>(text).is_err());
        }
        for provider in ["cargo", "deno", "custom"] {
            assert!(validate_override(provider, &mut RegistriesConfig::default()).is_err());
        }
        #[cfg(feature = "install")]
        for text in [
            "index='https://example/'",
            "extra_index='https://example/'",
            "registry='https://example/'",
        ] {
            let error = toml::from_str::<crate::config::DepsProviderEntry>(text).unwrap_err();
            assert!(error.message().contains("unknown field"));
        }
    }
}

#[cfg(test)]
mod native_candidates_tests {
    use super::*;
    #[test]
    fn python_system_configuration_candidates_are_tracked() {
        let temp = tempfile::tempdir().unwrap();
        let system = temp.path().join("system");
        let program_data = temp.path().join("program-data");
        let paths = native_files(temp.path(), "uv", &|key| match key {
            "XDG_CONFIG_DIRS" => Some(system.display().to_string()),
            "PROGRAMDATA" => Some(program_data.display().to_string()),
            _ => None,
        });
        assert!(paths.contains(&system.join("uv/uv.toml")));
        assert!(paths.contains(&program_data.join("uv/uv.toml")));
        #[cfg(not(windows))]
        assert!(paths.contains(&std::path::PathBuf::from("/etc/uv/uv.toml")));
    }

    #[test]
    fn nested_workspace_and_user_candidates_are_tracked_without_claiming_a_winner() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cwd = root.join("workspace/packages/app");
        std::fs::create_dir_all(&cwd).unwrap();
        for (program, names) in [
            ("pnpm", vec![".npmrc", "pnpm-workspace.yaml"]),
            ("yarn", vec![".yarnrc", ".yarnrc.yml"]),
            ("bun", vec!["bunfig.toml", ".npmrc"]),
        ] {
            let paths = native_files(&cwd, program, &|key| {
                (key == "HOME").then(|| root.join("home").display().to_string())
            });
            for name in names {
                assert!(paths.contains(&cwd.join(name)));
                assert!(paths.contains(&root.join("workspace").join(name)));
                assert!(paths.contains(&root.join("home").join(name)));
            }
        }
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    fn write(root: &Path, name: &str, text: &str) {
        let p = root.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    #[test]
    fn uv_toml_hides_sibling_settings_and_nearest_hides_parent() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        write(p, "uv.toml", "malformed!");
        write(
            p,
            "child/uv.toml",
            "index-url='https://native.example/simple'",
        );
        write(p, "child/pyproject.toml", "[tool.uv]\nindex=false");
        let d = discover_python_configuration(&p.join("child"), false, &|_| None).unwrap();
        assert_eq!(d.files, vec![p.join("child/uv.toml")]);
        assert!(!d.complex);
    }
    #[test]
    fn workspace_members_are_delegated_without_parsing_member_config() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        write(
            p,
            "pyproject.toml",
            "[tool.uv.workspace]\nmembers=['packages/*']",
        );
        write(p, "packages/a/uv.toml", "malformed!");
        let d = discover_python_configuration(&p.join("packages/a"), false, &|_| None).unwrap();
        assert!(d.workspace);
        assert_eq!(d.files, vec![p.join("pyproject.toml")]);
    }
    #[test]
    fn user_and_first_system_files_are_candidates_not_field_winners() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        for name in ["project/uv.toml", "user/uv/uv.toml", "system/uv/uv.toml"] {
            write(p, name, "index-url='https://native.example/simple'");
        }
        let d = discover_python_configuration(&p.join("project"), false, &|key| match key {
            "XDG_CONFIG_HOME" | "APPDATA" => Some(p.join("user").display().to_string()),
            "XDG_CONFIG_DIRS" | "PROGRAMDATA" => Some(p.join("system").display().to_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(d.files.len(), 3);
    }
    #[test]
    fn uv_boolean_and_global_argument_semantics() {
        for value in ["0", "false", "FALSE", "no", "off", ""] {
            assert!(!uv_env_enabled(Some(value)));
        }
        for value in ["1", "true", "unknown"] {
            assert!(uv_env_enabled(Some(value)));
        }
        for raw in [
            vec!["--verbose", "sync"],
            vec!["--directory", "somewhere", "pip", "install"],
            vec!["--no-config", "sync"],
            vec!["--offline", "lock"],
        ] {
            let args = raw.into_iter().map(String::from).collect::<Vec<_>>();
            assert!(uv_fetch(uv_command_args(&args)));
        }
    }
    #[tokio::test]
    async fn false_booleans_do_not_disable_osdk_indexes_but_explicit_context_does() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let mut ctx = super::tests::context(p);
        ctx.config.sources.registries.python.default = Some("https://osdk.example/simple/".into());
        for value in ["0", "false", "no", "off"] {
            let mut env = BTreeMap::from([
                ("UV_NO_CONFIG".into(), value.into()),
                ("UV_OFFLINE".into(), value.into()),
            ]);
            apply(
                &ctx,
                p,
                "uv",
                None,
                &["--verbose".into(), "sync".into()],
                &mut env,
            )
            .await
            .unwrap();
            assert_eq!(env["UV_DEFAULT_INDEX"], "https://osdk.example/simple/");
        }
        write(p, "uv.toml", "malformed!");
        for flags in [
            vec!["--config-file", "elsewhere.toml"],
            vec!["--project", "elsewhere"],
            vec!["--directory", "elsewhere"],
            vec!["-Celsewhere"],
            vec!["-ihttps://cli.example/simple"],
            vec!["--no-config"],
            vec!["--offline"],
        ] {
            let args = flags
                .into_iter()
                .chain(["sync"])
                .map(String::from)
                .collect::<Vec<_>>();
            let mut env = BTreeMap::new();
            let evidence = apply(&ctx, p, "uv", None, &args, &mut env).await.unwrap();
            assert!(env.is_empty());
            assert!(evidence.contains("authoritative"));
        }
    }
    #[test]
    fn freshness_tracks_creation_deletion_policy_and_invocation_material() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let first = fingerprint(p, "uv", "policy=native;--offline", &[]).unwrap();
        for name in [
            ".nvmrc",
            ".node-version",
            "package.json",
            "uv.toml",
            "pyproject.toml",
        ] {
            write(p, name, "secret");
            let changed = fingerprint(p, "uv", "policy=native;--offline", &[]).unwrap();
            assert_ne!(first, changed);
            assert!(!changed.contains("secret"));
            std::fs::remove_file(p.join(name)).unwrap();
            assert_eq!(
                first,
                fingerprint(p, "uv", "policy=native;--offline", &[]).unwrap()
            );
        }
        assert_ne!(
            first,
            fingerprint(p, "uv", "policy=osdk;--offline", &[]).unwrap()
        );
        assert_ne!(
            first,
            fingerprint(p, "uv", "policy=native;--project=other", &[]).unwrap()
        );
    }
}

#[cfg(test)]
mod invocation_tests {
    use super::*;
    #[tokio::test]
    async fn plain_requirements_receive_indexes_but_native_directives_are_preserved() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let mut ctx = super::tests::context(p);
        ctx.config.sources.registries.python.default =
            Some("https://default.example/simple/".into());
        ctx.config.sources.registries.python.indexes = Some(vec![
            "https://first.example/simple/".into(),
            "https://second.example/simple/".into(),
        ]);
        let args = ["pip", "install", "-r", "requirements.txt"].map(String::from);
        std::fs::write(p.join("requirements.txt"), "fixture==1.0\n").unwrap();
        let mut env = BTreeMap::new();
        apply(&ctx, p, "uv", None, &args, &mut env).await.unwrap();
        assert_eq!(
            env["UV_INDEX"],
            "https://first.example/simple/ https://second.example/simple/"
        );
        assert_eq!(env["UV_DEFAULT_INDEX"], "https://default.example/simple/");
        std::fs::write(
            p.join("requirements.txt"),
            "--index-url https://user:SECRET@native.example/simple\nfixture==1.0\n",
        )
        .unwrap();
        let mut env = BTreeMap::new();
        let reason = apply(&ctx, p, "uv", None, &args, &mut env).await.unwrap();
        assert!(env.is_empty());
        assert!(!reason.contains("SECRET"));
    }
    #[tokio::test]
    async fn constraints_and_positional_inputs_preserve_native_options() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let mut ctx = super::tests::context(p);
        ctx.config.sources.registries.python.default = Some("https://osdk.example/simple".into());
        std::fs::write(
            p.join("constraints.txt"),
            "--index-url https://user:SECRET@native.example/simple",
        )
        .unwrap();
        for raw in [
            vec!["pip", "install", "fixture", "-cconstraints.txt"],
            vec!["pip", "compile", "constraints.txt"],
            vec!["pip", "sync", "constraints.txt"],
        ] {
            let args = raw.into_iter().map(String::from).collect::<Vec<_>>();
            let mut env = BTreeMap::new();
            let reason = apply(&ctx, p, "uv", None, &args, &mut env).await.unwrap();
            assert!(env.is_empty());
            assert!(reason.contains("delegated"));
            assert!(!reason.contains("SECRET"));
        }
        let args = [
            "-C",
            "other",
            "pip",
            "install",
            "-rreq.txt",
            "--config-file",
            "alternate.toml",
        ]
        .map(String::from);
        let paths = invocation_files(p, "uv", &args).files;
        assert!(paths.contains(&p.join("other/req.txt")));
        assert!(paths.contains(&p.join("other/alternate.toml")));
    }
    #[tokio::test]
    async fn ambient_indexes_do_not_trigger_an_unused_complex_overlay() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(
            p.join("uv.toml"),
            "[[index]]\nname='internal'\nurl='https://native.example/simple'\n",
        )
        .unwrap();
        let mut ctx = super::tests::context(p);
        ctx.config.sources.registries.python.default = Some("https://osdk.example/simple".into());
        let mut env = BTreeMap::from([(
            "UV_DEFAULT_INDEX".into(),
            "https://invocation.example/simple".into(),
        )]);
        let reason = apply(&ctx, p, "uv", None, &["sync".into()], &mut env)
            .await
            .unwrap();
        assert_eq!(env["UV_DEFAULT_INDEX"], "https://invocation.example/simple");
        assert!(reason.contains("invocation environment"));
    }
    #[test]
    fn explicit_files_and_contexts_invalidate_fingerprints() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("other")).unwrap();
        let args = [
            "--config-file",
            "alternate.toml",
            "--project",
            "other",
            "sync",
        ]
        .map(String::from);
        let paths = invocation_files(p, "uv", &args).files;
        assert!(paths.contains(&p.join("alternate.toml")));
        assert!(paths.contains(&p.join("other/uv.toml")));
        let before = fingerprint(p, "uv", "invocation", &paths).unwrap();
        std::fs::write(p.join("alternate.toml"), "secret").unwrap();
        assert_ne!(before, fingerprint(p, "uv", "invocation", &paths).unwrap());
    }

    fn requirements_args() -> Vec<String> {
        ["pip", "install", "--requirements", "requirements.txt"]
            .map(String::from)
            .to_vec()
    }

    /// A nested `-r`/`-c` reference is part of the freshness set, resolved
    /// relative to the file that names it.
    ///
    /// This is the defect: only the entry file was hashed, so editing just the
    /// nested file left the fingerprint unchanged and the install was skipped.
    #[test]
    fn requirements_reference_closure_tracks_nested_files() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("requirements")).unwrap();
        std::fs::write(p.join("requirements.txt"), "-r requirements/base.txt\n").unwrap();
        std::fs::write(
            p.join("requirements/base.txt"),
            "-c ../constraints.txt\nosdk-deps-probe==1.0\n",
        )
        .unwrap();
        std::fs::write(p.join("constraints.txt"), "osdk-deps-probe==1.0\n").unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        for expected in [
            p.join("requirements.txt"),
            p.join("requirements/base.txt"),
            p.join("requirements/../constraints.txt"),
        ] {
            assert!(
                inputs.files.contains(&expected),
                "missing {expected:?}: {inputs:?}"
            );
        }
    }

    /// uv keeps the path used to open an included file as the base for its
    /// nested references. A direct file symlink therefore keeps the symlink's
    /// parent, rather than switching to the target's parent.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_file_keeps_its_spelled_parent_for_nested_references() {
        use std::os::unix::fs::symlink;

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("outside")).unwrap();
        std::fs::write(p.join("requirements.txt"), "-r alias.txt\n").unwrap();
        std::fs::write(p.join("outside/real.txt"), "-r child.txt\n").unwrap();
        std::fs::write(p.join("child.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(p.join("outside/child.txt"), "osdk-deps-probe==2.0\n").unwrap();
        symlink(p.join("outside/real.txt"), p.join("alias.txt")).unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("child.txt")), "{inputs:?}");
        assert!(
            !inputs.files.contains(&p.join("outside/child.txt")),
            "{inputs:?}"
        );
    }

    /// Lexically removing `..` before I/O changes filesystem resolution when a
    /// preceding component is a directory symlink. uv normalizes only its
    /// visited key and opens the original joined path.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_directory_preserves_parent_traversal_for_io() {
        use std::os::unix::fs::symlink;

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("outside/nested")).unwrap();
        std::fs::write(p.join("requirements.txt"), "-r link/inner.txt\n").unwrap();
        std::fs::write(p.join("outside/nested/inner.txt"), "-r ../base.txt\n").unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==2.0\n").unwrap();
        symlink(p.join("outside/nested"), p.join("link")).unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        let traversed = p.join("link/../base.txt");
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&traversed), "{inputs:?}");
        assert!(!inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==2.0\n").unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap(),
            "the file uv opens through the symlink must move the fingerprint"
        );
    }

    /// uv follows the first include recursively before visiting the next
    /// sibling. Pre-marking every sibling in a breadth-first queue can make a
    /// symlinked `..` path collide with a later local path and hash that later,
    /// physically different file instead.
    #[cfg(unix)]
    #[test]
    fn recursive_include_order_matches_uv_before_seen_collisions() {
        use std::os::unix::fs::symlink;

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("outside/nested")).unwrap();
        std::fs::write(p.join("requirements.txt"), "-r branch.txt\n-r base.txt\n").unwrap();
        std::fs::write(p.join("branch.txt"), "-r link/../base.txt\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==2.0\n").unwrap();
        symlink(p.join("outside/nested"), p.join("link")).unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        let traversed = p.join("link/../base.txt");
        assert!(inputs.files.contains(&traversed), "{inputs:?}");
        assert!(!inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==3.0\n").unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap()
        );
    }

    /// uv does not seed its recursive visited set with the command-line entry
    /// file. A nested symlink/`..` spelling may have the same lexical key while
    /// resolving to another physical file, and must still be read and hashed.
    #[cfg(unix)]
    #[test]
    fn the_entry_file_does_not_preseed_recursive_seen_paths() {
        use std::os::unix::fs::symlink;

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("outside/nested")).unwrap();
        std::fs::write(p.join("requirements.txt"), "-r link/../requirements.txt\n").unwrap();
        std::fs::write(p.join("outside/requirements.txt"), "osdk-deps-probe==1.0\n").unwrap();
        symlink(p.join("outside/nested"), p.join("link")).unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        let traversed = p.join("link/../requirements.txt");
        assert!(inputs.files.contains(&traversed), "{inputs:?}");
        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        std::fs::write(p.join("outside/requirements.txt"), "osdk-deps-probe==2.0\n").unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap()
        );
    }

    /// uv maintains separate visited sets for requirements and constraints.
    /// Equal lexical keys across `-r` and `-c` can resolve through a symlink to
    /// different files, and both physical inputs must affect freshness.
    #[cfg(unix)]
    #[test]
    fn requirements_and_constraints_have_separate_seen_paths() {
        use std::os::unix::fs::symlink;

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("outside/nested")).unwrap();
        std::fs::write(
            p.join("requirements.txt"),
            "-r link/../base.txt\n-c base.txt\n",
        )
        .unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==2.0\n").unwrap();
        symlink(p.join("outside/nested"), p.join("link")).unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(
            inputs.files.contains(&p.join("link/../base.txt")),
            "{inputs:?}"
        );
        assert!(inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==3.0\n").unwrap();
        let after_external = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        assert_ne!(before, after_external);
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==4.0\n").unwrap();
        assert_ne!(
            after_external,
            fingerprint(p, "uv", "install", &inputs.files).unwrap()
        );
    }

    /// Each command-line requirements input gets its own uv parser and visited
    /// sets. A collision reached from one entry must not suppress another.
    #[cfg(unix)]
    #[test]
    fn command_line_entries_have_separate_seen_paths() {
        use std::os::unix::fs::symlink;

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("outside/nested")).unwrap();
        std::fs::write(p.join("first.txt"), "-r link/../base.txt\n").unwrap();
        std::fs::write(p.join("second.txt"), "-r base.txt\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==2.0\n").unwrap();
        symlink(p.join("outside/nested"), p.join("link")).unwrap();
        let args = ["pip", "install", "-r", "first.txt", "-r", "second.txt"].map(String::from);

        let inputs = invocation_files(p, "uv", &args);
        assert!(
            inputs.files.contains(&p.join("link/../base.txt")),
            "{inputs:?}"
        );
        assert!(inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
    }

    /// uv starts every command-line input in requirements mode, including
    /// `-c`, `-b`, and `--overrides`. It reclassifies the entry contents only
    /// after parsing, while a `-c` inside the file switches recursive parsing
    /// to the separate constraint visited set.
    #[cfg(unix)]
    #[test]
    fn command_line_constraint_entries_start_in_requirements_mode() {
        use std::os::unix::fs::symlink;

        for flag in ["-c", "-b", "--overrides"] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path();
            std::fs::create_dir_all(p.join("outside/nested")).unwrap();
            std::fs::write(
                p.join("constraint-root.txt"),
                "-r link/../base.txt\n-c base.txt\n",
            )
            .unwrap();
            std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
            std::fs::write(p.join("outside/base.txt"), "osdk-deps-probe==2.0\n").unwrap();
            symlink(p.join("outside/nested"), p.join("link")).unwrap();
            let args = ["pip", "install", flag, "constraint-root.txt"].map(String::from);

            let inputs = invocation_files(p, "uv", &args);
            assert!(
                inputs.files.contains(&p.join("link/../base.txt")),
                "{flag}: {inputs:?}"
            );
            assert!(
                inputs.files.contains(&p.join("base.txt")),
                "{flag}: {inputs:?}"
            );
        }
    }

    /// Changing only the nested file changes the fingerprint; leaving it alone
    /// keeps it stable.
    #[test]
    fn only_a_nested_reference_change_moves_the_fingerprint() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r base.txt\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        let args = requirements_args();
        let inputs = invocation_files(p, "uv", &args);
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        assert_eq!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap(),
            "unchanged inputs must stay fresh"
        );
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==2.0\n").unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap(),
            "editing only the referenced file must be stale"
        );
        std::fs::remove_file(p.join("base.txt")).unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap(),
            "deleting the referenced file must be stale"
        );
    }

    /// A missing referenced file is tracked, not treated as incomplete: the
    /// fingerprint records the zero-byte marker, so creating it later is stale.
    #[test]
    fn a_missing_referenced_file_is_tracked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r absent.txt\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("absent.txt")), "{inputs:?}");

        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        std::fs::write(p.join("absent.txt"), "osdk-deps-probe==2.0\n").unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap()
        );
    }

    /// References that cannot be followed locally are reported, not guessed.
    #[test]
    fn remote_and_interpolated_references_are_incomplete() {
        for line in [
            "-r https://example.invalid/requirements.txt",
            "-r ${PROJECT_DIR}/requirements.txt",
            "-c $HOME/constraints.txt",
        ] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path();
            std::fs::write(p.join("requirements.txt"), format!("{line}\n")).unwrap();
            let inputs = invocation_files(p, "uv", &requirements_args());
            assert!(inputs.incomplete.is_some(), "{line}: {inputs:?}");
            assert!(
                !inputs
                    .files
                    .iter()
                    .any(|path| path.to_string_lossy().contains("://")),
                "{line}: {inputs:?}"
            );
        }
    }

    /// A cycle between two requirements files converges instead of looping.
    #[test]
    fn a_reference_cycle_terminates() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r a.txt\n").unwrap();
        std::fs::write(p.join("a.txt"), "-r b.txt\n").unwrap();
        std::fs::write(p.join("b.txt"), "-r a.txt\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("a.txt")), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("b.txt")), "{inputs:?}");
    }

    /// Comments are not references, and quoted paths with spaces survive.
    #[test]
    fn comments_are_ignored_and_quoted_paths_are_tracked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::create_dir_all(p.join("dir with space")).unwrap();
        std::fs::write(
            p.join("requirements.txt"),
            "# -r commented.txt\n-r \"dir with space/req.txt\"\nosdk-deps-probe==1.0 # inline\n",
        )
        .unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(
            inputs.files.contains(&p.join("dir with space/req.txt")),
            "{inputs:?}"
        );
        assert!(
            !inputs.files.contains(&p.join("commented.txt")),
            "{inputs:?}"
        );
    }

    /// uv treats the whole option remainder as one path, applies POSIX
    /// unquoting, and strips `#` comments before unquoting. Whitespace token
    /// splitting would silently hash a different file in all three cases.
    #[test]
    fn unquoted_escaped_and_commented_space_paths_are_tracked() {
        for line in [
            "-r dir with space/req.txt",
            r"-r dir\ with\ space/req.txt",
            "-r dir with space/req.txt#comment",
        ] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path();
            std::fs::create_dir_all(p.join("dir with space")).unwrap();
            std::fs::write(p.join("requirements.txt"), format!("{line}\n")).unwrap();
            std::fs::write(p.join("dir with space/req.txt"), "osdk-deps-probe==1.0\n").unwrap();
            let inputs = invocation_files(p, "uv", &requirements_args());
            assert!(inputs.incomplete.is_none(), "{line}: {inputs:?}");
            assert!(
                inputs.files.contains(&p.join("dir with space/req.txt")),
                "{line}: {inputs:?}"
            );
        }
    }

    /// uv accepts a UTF-8 BOM before the first option. Leaving it attached to
    /// `-r` would skip the reference and let nested edits look fresh.
    #[test]
    fn a_utf8_bom_does_not_hide_the_first_reference() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "\u{feff}-r base.txt\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
    }

    /// uv's option-value parser accepts a newline as separating whitespace,
    /// including after spaces. Both spellings must track the following path.
    #[test]
    fn a_reference_value_on_the_next_line_is_tracked() {
        for contents in ["-r\nbase.txt\n", "-r \nbase.txt\n", "-r\n\nbase.txt\n"] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path();
            std::fs::write(p.join("requirements.txt"), contents).unwrap();
            std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();

            let inputs = invocation_files(p, "uv", &requirements_args());
            assert!(inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
        }
    }

    /// uv only consumes a following line for a bare option separated by
    /// whitespace. An empty `=` value or an inline comment remains an error and
    /// must not invent a reference to the next line.
    #[test]
    fn invalid_empty_reference_values_do_not_take_the_next_line() {
        for contents in ["-r=\nbase.txt\n", "-r # comment\nbase.txt\n"] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path();
            std::fs::write(p.join("requirements.txt"), contents).unwrap();
            std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();

            let inputs = invocation_files(p, "uv", &requirements_args());
            assert!(!inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
        }
    }

    /// uv accepts old-style bare CR line endings. Treating the whole file as
    /// one line would fold the second option into the first option's path.
    #[test]
    fn bare_cr_line_endings_keep_each_reference() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r first.txt\r-r second.txt\r").unwrap();
        std::fs::write(p.join("first.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(p.join("second.txt"), "osdk-deps-probe==1.0\n").unwrap();

        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.files.contains(&p.join("first.txt")), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("second.txt")), "{inputs:?}");
    }

    /// uv 0.13.1 accepts both `-r=path` and `-rpath` on its command line, but a
    /// requirements file accepts only `-r=path`. Keep both parsers aligned with
    /// the native grammar instead of assuming the short option behaves the same
    /// in both places.
    #[test]
    fn short_option_syntax_matches_uv_command_and_file_grammars() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("entry.txt"), "osdk-deps-probe==1.0\n").unwrap();
        for argument in ["-r=entry.txt", "-rentry.txt"] {
            let args = ["pip", "install", argument].map(String::from);
            let inputs = invocation_files(p, "uv", &args);
            assert!(inputs.files.contains(&p.join("entry.txt")), "{inputs:?}");
        }

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r=base.txt\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.files.contains(&p.join("base.txt")), "{inputs:?}");

        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-rbase.txt\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(!inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
    }

    /// uv 0.13.1 does not join a trailing backslash to the next line for an
    /// included requirements file: both `-r \\` and `-r=\\` try to include the
    /// containing directory and the command fails. Freshness must likewise not
    /// invent a reference to the next line's package/path token.
    #[test]
    fn line_continuations_do_not_invent_requirements_references() {
        for prefix in ["-r \\", "-r=\\"] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path();
            std::fs::write(p.join("requirements.txt"), format!("{prefix}\nbase.txt\n")).unwrap();
            std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\n").unwrap();
            let inputs = invocation_files(p, "uv", &requirements_args());
            assert!(!inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
        }
    }

    /// CRLF line endings are what uv accepts and must not hide a local include.
    #[test]
    fn crlf_references_are_tracked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r base.txt\r\n").unwrap();
        std::fs::write(p.join("base.txt"), "osdk-deps-probe==1.0\r\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("base.txt")), "{inputs:?}");
    }

    /// `file:` URIs name a local file through URL syntax. Joining the raw URI
    /// onto the containing directory produced a `file:/...` path that never
    /// existed, so the real file's contents never entered the fingerprint.
    #[test]
    fn absolute_file_uri_references_are_tracked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let base = p.join("base.txt");
        std::fs::write(&base, "osdk-deps-probe==1.0\n").unwrap();
        std::fs::write(
            p.join("requirements.txt"),
            format!("-r {}\n", file_uri(&base)),
        )
        .unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&base), "{inputs:?}");
        assert!(
            !inputs
                .files
                .iter()
                .any(|path| path.to_string_lossy().contains("file:")),
            "the URI itself is not a path: {inputs:?}"
        );
    }

    /// `%XX` escapes are URL syntax, not literal characters. The decoded path
    /// is what uv opens, so that is what the fingerprint has to include.
    #[test]
    fn percent_encoded_file_uri_references_are_tracked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let directory = p.join("a b");
        std::fs::create_dir_all(&directory).unwrap();
        let base = directory.join("base.txt");
        std::fs::write(&base, "osdk-deps-probe==1.0\n").unwrap();
        let uri = file_uri(&base).replace(' ', "%20");
        std::fs::write(p.join("requirements.txt"), format!("-r {uri}\n")).unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&base), "{inputs:?}");
    }

    /// A file URL with a remote host is rejected by uv itself. Freshness cannot
    /// read it either, so it must be incomplete rather than hashed as a path.
    #[test]
    fn non_local_file_uri_is_incomplete() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(
            p.join("requirements.txt"),
            "-r file://example.com/req.txt\n",
        )
        .unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        let reason = inputs.incomplete.expect("a non-local host is incomplete");
        assert!(reason.contains("non-local host"), "{reason}");
    }

    /// uv anchors a relative `file:` URI at the URL root, not at the containing
    /// file. That base is platform-specific, so it is reported rather than
    /// guessed at.
    #[test]
    fn relative_file_uri_is_incomplete() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r file:base.txt\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        let reason = inputs
            .incomplete
            .expect("a relative file URL is incomplete");
        assert!(reason.contains("relative"), "{reason}");
    }

    fn file_uri(path: &Path) -> String {
        let text = path.to_string_lossy().replace('\\', "/");
        if text.starts_with('/') {
            // `file:/abs`, the form uv accepts and the one a user writes for a
            // Unix path. A Windows drive path needs the empty-authority form.
            format!("file:{text}")
        } else {
            format!("file:///{text}")
        }
    }

    /// `-r -` is dynamic input. Freshness must not consume stdin while deciding,
    /// but it also must not call a closure complete when those bytes are absent.
    #[test]
    fn stdin_reference_is_incomplete_without_being_tracked_as_a_file() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r -\n").unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        assert_eq!(
            inputs.incomplete.as_deref(),
            Some("a referenced requirements file comes from standard input; its contents cannot be tracked before execution"),
            "{inputs:?}"
        );
        assert!(
            !inputs.files.iter().any(|path| path.ends_with("-")),
            "stdin is not a file: {inputs:?}"
        );
    }

    /// The whole closure is hashed, not just the first level: editing the
    /// deepest file must move the fingerprint.
    #[test]
    fn editing_the_deepest_nested_file_is_stale() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r mid.txt\n").unwrap();
        std::fs::write(p.join("mid.txt"), "-c deep.txt\n").unwrap();
        std::fs::write(p.join("deep.txt"), "osdk-deps-probe==1.0\n").unwrap();
        let args = requirements_args();
        let inputs = invocation_files(p, "uv", &args);
        assert!(inputs.incomplete.is_none(), "{inputs:?}");
        assert!(inputs.files.contains(&p.join("deep.txt")), "{inputs:?}");
        let before = fingerprint(p, "uv", "install", &inputs.files).unwrap();
        std::fs::write(p.join("deep.txt"), "osdk-deps-probe==2.0\n").unwrap();
        assert_ne!(
            before,
            fingerprint(p, "uv", "install", &inputs.files).unwrap(),
            "editing the deepest referenced file must be stale"
        );
    }

    /// The cumulative tracking cap stops the walk and reports the closure as
    /// incomplete instead of silently hashing a truncated set.
    #[test]
    fn reference_closure_limit_is_reported_as_incomplete() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let mut entry = String::new();
        for index in 0..=MAX_REFERENCE_CLOSURE_FILES {
            entry.push_str(&format!("-r f{index}.txt\n"));
            std::fs::write(p.join(format!("f{index}.txt")), "").unwrap();
        }
        std::fs::write(p.join("requirements.txt"), entry).unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        let reason = inputs.incomplete.expect("over the cap must be incomplete");
        assert!(reason.contains("exceeds"), "{reason}");
    }

    /// A referenced file that exists but cannot be read makes the closure
    /// incomplete. It must not be hashed (that would turn every deps command
    /// into an I/O error) and must not be treated as a complete set.
    #[cfg(unix)]
    #[test]
    fn unreadable_reference_is_incomplete_and_not_hashed() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        std::fs::write(p.join("requirements.txt"), "-r secret.txt\n").unwrap();
        std::fs::write(p.join("secret.txt"), "osdk-deps-probe==1.0\n").unwrap();
        std::fs::set_permissions(p.join("secret.txt"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let inputs = invocation_files(p, "uv", &requirements_args());
        let reason = inputs
            .incomplete
            .as_deref()
            .expect("unreadable must be incomplete");
        assert!(reason.contains("could not be read"), "{reason}");
        assert!(
            !inputs.files.contains(&p.join("secret.txt")),
            "an unreadable file must not be hashed: {inputs:?}"
        );
        std::fs::set_permissions(p.join("secret.txt"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
}
