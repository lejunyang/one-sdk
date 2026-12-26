//! Host executables are execution targets, never managed installations.
//! Discovery performs no subprocesses. Only explicit verification executes a
//! bounded version probe. `system` is opt-in and is never appended by defaults.
//! Unselected shims have their own narrower PATH-only execution path.
#[cfg(feature = "install")]
pub mod diagnostics;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::backend::registry::Registry;
use crate::backend::{Backend, Ctx};
use crate::config::{ToolConflictPolicy, ToolSource};
use crate::error::{Error, Result};
use crate::process::{
    CaptureLimits, CommandOutcome, CommandRunner, CommandSpec, SystemCommandRunner,
};
use crate::version::resolver::{ActiveVersion, SelectionEvidence};
use crate::version::{ToolRequest, VersionInfo, VersionSpec};

#[derive(Debug, Clone)]
pub enum ExecutionTarget {
    Managed(ActiveVersion),
    System(SystemTarget),
}

#[derive(Debug, Clone)]
pub struct SystemTarget {
    pub tool: String,
    /// Absolute invocation path, retaining native symlink/launcher layout.
    pub executable: PathBuf,
    pub origin: String,
    pub version: Option<String>,
    pub env: BTreeMap<String, String>,
    canonical: PathBuf,
    identity: std::sync::Arc<same_file::Handle>,
}

pub struct Selection {
    pub target: Option<ExecutionTarget>,
    pub evidence: Vec<SelectionEvidence>,
}

pub fn enabled(ctx: &Ctx) -> bool {
    ctx.config
        .settings
        .precedence
        .tool_order
        .contains(&ToolSource::System)
}

/// Explicitly audited executable identities. Locator variables are a separate
/// allowlist: global install/cache directories are not runtime homes.
fn adapter(tool: &str) -> Option<(&'static [&'static str], Option<&'static str>)> {
    Some(match tool {
        "node" => (&["node"], None),
        "python" => (&["python3", "python"], Some("VIRTUAL_ENV")),
        "go" => (&["go"], Some("GOROOT")),
        "java" => (&["java"], Some("JAVA_HOME")),
        "npm" => (&["npm"], None),
        "pnpm" => (&["pnpm"], None),
        "yarn" => (&["yarn"], None),
        "bun" => (&["bun"], None),
        "deno" => (&["deno"], None),
        "zig" => (&["zig"], None),
        _ => return None,
    })
}

pub(crate) const APPLIED_GOPROXY: &str = "OSDK_APPLIED_GOPROXY";

/// An osdk activation's locator is output, not an ambient system choice.
///
/// So a variable the activation manages reads as the value it captured before
/// setting it -- `None` when there was none -- rather than its own output.
/// For GOPROXY, an explicit change since activation is a native source choice.
pub fn original_env(key: &str) -> Option<OsString> {
    let current = std::env::var_os(key);
    if key == "GOPROXY"
        && current
            .as_ref()
            .is_some_and(|value| std::env::var_os(APPLIED_GOPROXY).as_ref() == Some(value))
        && !std::env::var("OSDK_MANAGED_ENV")
            .unwrap_or_default()
            .split(',')
            .any(|key| key == "GOPROXY")
    {
        return None;
    }
    if std::env::var("OSDK_MANAGED_ENV")
        .unwrap_or_default()
        .split(',')
        .any(|k| k == key)
        && (key != "GOPROXY"
            || current
                .as_ref()
                .is_some_and(|value| std::env::var_os(APPLIED_GOPROXY).as_ref() == Some(value)))
    {
        return (std::env::var(format!("OSDK_ORIG_{key}_PRESENT"))
            .ok()
            .as_deref()
            == Some("1"))
        .then(|| std::env::var_os(format!("OSDK_ORIG_{key}")))
        .flatten();
    }
    current
}

/// The current PATH with the active segment removed. Other entries, including
/// directories added after activation, remain in their original order.
pub fn ambient_path() -> OsString {
    if std::env::var_os("OSDK_ORIGINAL_PATH_SET").is_some() {
        return std::env::var_os("OSDK_ORIGINAL_PATH").unwrap_or_default();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(added) = std::env::var_os("OSDK_ADDED_PATH") else {
        return path;
    };
    let marker = std::env::var_os("OSDK_ADDED_PATH_MATCH");
    let moved = std::env::var_os("OSDK_ZSH_PATH_MOVED");
    remove_path_segment(
        path_entries(&path),
        &added_path_entries(&added),
        marker.as_deref(),
        moved.as_deref(),
    )
    .join(OsStr::new(PATH_SEPARATOR))
}

const PATH_SEPARATOR: &str = if cfg!(windows) { ";" } else { ":" };

pub(crate) const PATH_RECORD_VARS: [&str; 6] = [
    "OSDK_ADDED_PATH",
    "OSDK_ADDED_PATH_MATCH",
    "OSDK_ZSH_PATH_MOVED",
    "OSDK_ZSH_PATH_PENDING", // Discard the speculative record from earlier builds.
    "OSDK_ORIGINAL_PATH",
    "OSDK_ORIGINAL_PATH_SET",
];

/// Drop the inherited bookkeeping when passing a rebuilt PATH to a child.
pub fn clear_path_record(command: &mut std::process::Command) {
    for key in PATH_RECORD_VARS {
        command.env_remove(key);
    }
}

/// Replace inherited PATH bookkeeping with the prefix just assigned by this
/// caller. The ambient suffix can contain another copy of the prefix.
pub fn apply_path_record(command: &mut std::process::Command, path: &OsStr, prefix_len: usize) {
    clear_path_record(command);
    command.envs(path_prefix_record(path, prefix_len).into_iter().flatten());
}

pub(crate) fn clear_mapped_path_record(env: &mut std::collections::BTreeMap<String, String>) {
    #[cfg(windows)]
    env.retain(|name, _| {
        !PATH_RECORD_VARS
            .iter()
            .any(|key| key.eq_ignore_ascii_case(name))
    });
    #[cfg(not(windows))]
    for key in PATH_RECORD_VARS {
        env.remove(key);
    }
}

pub(crate) fn path_prefix_record(
    path: &OsStr,
    prefix_len: usize,
) -> Option<Vec<(&'static str, OsString)>> {
    if prefix_len == 0 {
        return None;
    }
    let entries = path_entries(path);
    let prefix = entries.get(..prefix_len)?;
    if prefix.iter().any(|entry| entry.is_empty()) {
        return None;
    }
    #[cfg(windows)]
    let comparable: Vec<_> = entries
        .iter()
        .map(|entry| comparable_path_entry(entry))
        .collect();
    #[cfg(not(windows))]
    let comparable = &entries;
    let count = comparable
        .windows(prefix_len)
        .filter(|window| *window == &comparable[..prefix_len])
        .count();
    Some(vec![
        ("OSDK_ADDED_PATH", prefix.join(OsStr::new(PATH_SEPARATOR))),
        ("OSDK_ADDED_PATH_MATCH", format!("1/{count}").into()),
    ])
}

#[cfg(test)]
fn without_added_entries(
    path: &OsStr,
    added: &OsStr,
    marker: Option<&OsStr>,
    moved: Option<&OsStr>,
) -> OsString {
    remove_path_segment(
        path_entries(path),
        &added_path_entries(added),
        marker,
        moved,
    )
    .join(OsStr::new(PATH_SEPARATOR))
}

fn remove_path_segment(
    mut entries: Vec<OsString>,
    added: &[OsString],
    marker: Option<&OsStr>,
    moved: Option<&OsStr>,
) -> Vec<OsString> {
    if let Some(start) = path_segment_start(&entries, added, marker) {
        entries.drain(start..start + added.len());
        if let Some(moved) = moved.filter(|_| marker.is_some()) {
            restore_zsh_path_entries(&mut entries, start, added, moved);
        }
    }
    entries
}

fn path_segment_start(
    entries: &[OsString],
    added: &[OsString],
    marker: Option<&OsStr>,
) -> Option<usize> {
    // A legacy list claims the first complete match. A present but malformed
    // marker cannot claim any segment.
    let (rank, expected) = match marker {
        None => (1, None),
        Some(marker) => {
            let (rank, count) = parse_path_marker(marker)?;
            (rank, Some(count))
        }
    };
    if added.is_empty() || added.iter().any(|entry| entry.is_empty()) {
        return None;
    }

    #[cfg(windows)]
    let (entries, added) = (
        entries
            .iter()
            .map(|entry| comparable_path_entry(entry))
            .collect::<Vec<_>>(),
        added
            .iter()
            .map(|entry| comparable_path_entry(entry))
            .collect::<Vec<_>>(),
    );
    let (mut found, mut start) = (0, None);
    for (index, window) in entries.windows(added.len()).enumerate() {
        if window == added {
            found += 1;
            if found == rank {
                start = Some(index);
                if expected.is_none() {
                    break;
                }
            }
        }
    }
    start.filter(|_| expected.is_none_or(|expected| expected == found))
}

fn parse_path_marker(marker: &OsStr) -> Option<(usize, usize)> {
    let (rank, count) = marker.to_str()?.split_once('/')?;
    let decimal = |value: &str| {
        if value.starts_with(['0', '+']) {
            return None;
        }
        value.parse::<usize>().ok()
    };
    let (rank, count) = (decimal(rank)?, decimal(count)?);
    (rank <= count).then_some((rank, count))
}

// Mirrors path-restore.sh. Resolve anchors against the surviving PATH, then
// insert records in their original order, including repeated and empty entries.
fn restore_zsh_path_entries(
    entries: &mut Vec<OsString>,
    slot: usize,
    added: &[OsString],
    moved: &OsStr,
) {
    let mut fields = zsh_record_fields(moved);

    if fields.pop().is_none_or(|last| !last.is_empty()) || !fields.len().is_multiple_of(4) {
        return;
    }
    let find = |anchor: &OsStr| {
        #[cfg(windows)]
        {
            let anchor = comparable_path_entry(anchor);
            entries
                .iter()
                .position(|entry| comparable_path_entry(entry) == anchor)
        }
        #[cfg(not(windows))]
        {
            entries.iter().position(|entry| entry == anchor)
        }
    };
    let mut restored = Vec::with_capacity(fields.len() / 4);
    let mut fields = fields.into_iter();
    while let (Some(flags), Some(left), Some(right), Some(entry)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        let at = match flags.to_str() {
            Some("d") => continue,
            Some("a" | "b") => slot,
            Some("al" | "bl") => find(&left).map_or(entries.len(), |index| index + 1),
            Some("ar" | "br") => find(&right).unwrap_or(entries.len()),
            Some("alr" | "blr") => find(&left)
                .map(|index| index + 1)
                .or_else(|| find(&right))
                .unwrap_or(entries.len()),
            _ => return,
        };
        #[cfg(windows)]
        let entry = {
            let entry = posix_to_windows_path(&entry.to_string_lossy());
            if entry.contains(';') {
                OsString::from(format!("\"{entry}\""))
            } else {
                OsString::from(entry)
            }
        };
        // An entry the removed segment displaced always returns. A duplicate
        // Zsh collapsed returns only while a copy is still on PATH, so a copy
        // deleted since activation stays deleted.
        let same = |item: &OsString| {
            #[cfg(windows)]
            {
                comparable_path_entry(item) == comparable_path_entry(&entry)
            }
            #[cfg(not(windows))]
            {
                item == &entry
            }
        };
        if !added.iter().any(same) && !entries.iter().any(same) {
            continue;
        }
        restored.push((at, entry));
    }

    // Insert right-to-left so indexes still refer to the original survivors.
    restored.sort_by_key(|(index, _)| *index);
    for (index, entry) in restored.into_iter().rev() {
        entries.insert(index, entry);
    }
}

fn zsh_record_fields(value: &OsStr) -> Vec<OsString> {
    #[cfg(not(windows))]
    return path_entries(value);
    #[cfg(windows)]
    value
        .to_string_lossy()
        .split(':')
        .map(OsString::from)
        .collect()
}

/// Git Bash on Windows writes a colon-separated MSYS list that reaches a
/// native process unconverted, while PowerShell writes the platform format.
pub(crate) fn added_path_entries(value: &OsStr) -> Vec<OsString> {
    #[cfg(windows)]
    if let Some(value) = value
        .to_str()
        .filter(|value| !value.contains(';') && value.starts_with('/'))
    {
        return value.split(':').map(OsString::from).collect();
    }
    path_entries(value)
}

#[cfg(not(windows))]
fn path_entries(value: &OsStr) -> Vec<OsString> {
    std::env::split_paths(value)
        .map(PathBuf::into_os_string)
        .collect()
}

#[cfg(windows)]
fn path_entries(value: &OsStr) -> Vec<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    // Windows PATH uses quotes to protect embedded semicolons. Keep those
    // quotes in the retained entries, even though they are just separators
    // for the purposes of comparing directory names.
    let units: Vec<_> = value.encode_wide().collect();
    let mut quoted = false;
    units
        .split(|&unit| {
            if unit == u16::from(b'"') {
                quoted = !quoted;
            }
            unit == u16::from(b';') && !quoted
        })
        .map(OsString::from_wide)
        .collect()
}

#[cfg(windows)]
fn posix_to_windows_path(entry: &str) -> String {
    let bytes = entry.as_bytes();
    if bytes.len() >= 2
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && (bytes.len() == 2 || bytes[2] == b'/')
    {
        let drive = (bytes[1] as char).to_ascii_uppercase();
        let rest = entry[2..].replace('/', "\\");
        return format!("{drive}:{}", if rest.is_empty() { "\\" } else { &rest });
    }
    entry.to_string()
}

#[cfg(windows)]
fn comparable_path_entry(entry: &OsStr) -> String {
    posix_to_windows_path(&entry.to_string_lossy().replace('"', ""))
        .replace('/', "\\")
        .to_lowercase()
}

fn excluded(ctx: &Ctx, path: &Path) -> bool {
    let Ok(canonical) = dunce::canonicalize(path) else {
        return true;
    };
    if [&ctx.dirs.data, &ctx.dirs.installs, &ctx.dirs.store]
        .iter()
        .any(|root| dunce::canonicalize(root).is_ok_and(|root| canonical.starts_with(root)))
    {
        return true;
    }
    is_osdk_dispatcher(ctx, path)
}

/// Detect a launcher resolving back to osdk, including copied binaries and
/// generated script wrappers. An inherited tool name does not prove recursion:
/// a real runtime may legitimately start another instance through its shim.
pub fn is_osdk_dispatcher(ctx: &Ctx, path: &Path) -> bool {
    let identities = [
        std::env::current_exe().ok(),
        crate::shim::find_shim_binary(&ctx.dirs),
        Some(
            ctx.dirs
                .data
                .join("bin")
                .join(format!("osdk-shim{}", std::env::consts::EXE_SUFFIX)),
        ),
    ];
    if identities
        .into_iter()
        .flatten()
        .any(|p| same_file::is_same_file(path, &p).unwrap_or(false) || same_contents(path, &p))
    {
        return true;
    }
    // Generated wrappers can be copied outside their original directory.
    if let Ok(file) = std::fs::File::open(path) {
        let mut bytes = Vec::new();
        let _ = file.take(4096).read_to_end(&mut bytes);
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("osdk-shim") || text.contains("OSDK_SHIM_ACTIVE") {
            return true;
        }
    }
    false
}

fn same_contents(a: &Path, b: &Path) -> bool {
    if !matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if a.len() == b.len()) {
        return false;
    }
    fn hash(path: &Path) -> Option<blake3::Hash> {
        let mut file = std::fs::File::open(path).ok()?;
        let mut hash = blake3::Hasher::new();
        let mut buffer = [0; 8192];
        loop {
            let n = file.read(&mut buffer).ok()?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        Some(hash.finalize())
    }
    matches!((hash(a), hash(b)), (Some(a), Some(b)) if a == b)
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    #[cfg(windows)]
    {
        // Arbitrary cmd/bat/PowerShell wrappers are not audited system targets.
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            return false;
        }
    }
    true
}

fn find_in(ctx: &Ctx, dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names.iter().find_map(|name| {
        let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        (executable(&path) && !excluded(ctx, &path)).then_some(path)
    })
}

fn on_ambient_path<T>(mut candidate: impl FnMut(&Path) -> Option<T>) -> Option<T> {
    // Empty and relative entries would allow the working directory to take
    // over a command. Only absolute PATH directories are eligible.
    std::env::split_paths(&ambient_path())
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| candidate(&dir))
}

enum SelectionScope<'a> {
    Active,
    Declared,
    Directory {
        registry: &'a Registry,
        command: Option<&'a str>,
    },
}

impl SelectionScope<'_> {
    // Called only when PATH's first eligible java has no matching compiler.
    // An explicit Java request or a JVM tool must still see that error.
    fn may_skip_path_jre(&self, ctx: &Ctx, cwd: &Path) -> Result<bool> {
        let Self::Directory { registry, command } = self else {
            return Ok(false);
        };
        let needs_jdk = |tool: &str| tool == "java" || crate::shim::requires_external_jdk(tool);
        // Like task tool resolution, a registered key takes precedence over
        // its value. Only an unregistered key can name another tool by value.
        for (key, spec) in &ctx.config.tools {
            let backend = registry.get(key).ok().or_else(|| {
                let request = ToolRequest::parse(spec).ok()?;
                registry.get(&request.backend).ok()
            });
            if backend.is_some_and(|b| needs_jdk(b.id())) {
                return Ok(false);
            }
        }
        for backend in registry.all().iter().filter(|b| needs_jdk(b.id())) {
            if command.is_some_and(|name| {
                name == backend.id()
                    || backend.aliases().contains(&name)
                    || backend
                        .declared_bin_names()
                        .iter()
                        .any(|bin| bin.eq_ignore_ascii_case(name))
            }) {
                return Ok(false);
            }
            // The merged config includes only the nearest .tool-versions.
            // Ancestors can still select another tool under its id or alias.
            let names = std::iter::once(backend.id()).chain(backend.aliases().iter().copied());
            for name in names {
                if name == "java" {
                    continue; // The resolver already checked Java's own declaration.
                }
                let files = if name == backend.id() {
                    backend.idiomatic_files()
                } else {
                    &[]
                };
                if crate::version::resolver::resolve_active_config_declared(
                    name,
                    cwd,
                    &ctx.config,
                    files,
                )?
                .is_some()
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

fn discover(
    ctx: &Ctx,
    tool: &str,
    cwd: &Path,
    scope: SelectionScope<'_>,
) -> Result<Option<SystemTarget>> {
    let Some((names, home)) = adapter(tool) else {
        return Ok(None);
    };
    let mut env = BTreeMap::new();
    let mut chosen = None;
    if let Some(key) = home {
        if let Some(value) = original_env(key).filter(|v| !v.is_empty()) {
            let root = PathBuf::from(value);
            if !root.is_absolute() {
                return Err(Error::config(format!(
                    "system {tool}: {key} must be an absolute directory"
                )));
            }
            let subdir = if cfg!(windows) && tool == "python" {
                "Scripts"
            } else {
                "bin"
            };
            let path = find_in(ctx, &root.join(subdir), names).ok_or_else(|| {
                Error::config(format!(
                    "system {tool}: {key} does not contain an eligible external executable"
                ))
            })?;
            env.insert(
                key.to_string(),
                root.to_str()
                    .ok_or_else(|| Error::config("system tool home must be valid Unicode"))?
                    .to_owned(),
            );
            chosen = Some((path, key.to_string()));
        }
    }
    if chosen.is_none() {
        chosen = on_ambient_path(|dir| find_in(ctx, dir, names)).map(|path| (path, "PATH".into()));
    }
    let Some((mut executable, origin)) = chosen else {
        return Ok(None);
    };
    let canonical = dunce::canonicalize(&executable).map_err(|e| Error::io(&executable, e))?;
    if tool == "java" {
        let root = canonical
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| Error::config("system Java has no JDK home"))?;
        if find_in(ctx, &root.join("bin"), &["javac"]).is_none() {
            if origin == "PATH" && scope.may_skip_path_jre(ctx, cwd)? {
                return Ok(None);
            }
            return Err(Error::config("system Java requires a JDK with javac"));
        }
        if env
            .get("JAVA_HOME")
            .is_some_and(|declared| dunce::canonicalize(declared).ok().as_deref() != Some(root))
        {
            return Err(Error::config(
                "JAVA_HOME and its java executable identify different JDK homes",
            ));
        }
        // Alternatives symlinks for java and javac may point at
        // different JDKs. Bind all companions to java's actual home.
        executable = canonical.clone();
        env.insert(
            "JAVA_HOME".into(),
            root.to_str()
                .ok_or_else(|| Error::config("system tool home must be valid Unicode"))?
                .to_owned(),
        );
    }
    let identity = std::sync::Arc::new(
        same_file::Handle::from_path(&executable).map_err(|e| Error::io(&executable, e))?,
    );
    Ok(Some(SystemTarget {
        tool: tool.into(),
        executable,
        origin,
        version: None,
        env,
        canonical,
        identity,
    }))
}

pub const SHIM_HOST_FALLBACK_ENV: &str = "OSDK_SHIM_HOST_FALLBACK";

pub struct ShimHostCommand {
    pub bin_dirs: Vec<PathBuf>,
    pub executable: PathBuf,
    /// A native Windows npm launcher is run as its JS entry through Node.
    pub script: Option<PathBuf>,
    pub env: BTreeMap<OsString, OsString>,
}

fn shim_host_file(ctx: &Ctx, path: &Path, cli: Option<&Path>) -> bool {
    ![&ctx.dirs.data, &ctx.dirs.installs, &ctx.dirs.store]
        .iter()
        .any(|root| path.starts_with(root))
        && !excluded(ctx, path)
        && !cli.is_some_and(|cli| {
            same_file::is_same_file(path, cli).unwrap_or(false) || same_contents(path, cli)
        })
}

fn shim_host_exe(ctx: &Ctx, dir: &Path, name: &str, cli: Option<&Path>) -> Option<PathBuf> {
    let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    (executable(&path) && shim_host_file(ctx, &path, cli)).then_some(path)
}

/// Resolve and qualify an unselected static shim. This neither participates in
/// source precedence nor mutates installation or package-manager state.
pub fn shim_host_command(ctx: &Ctx, tool: &str, name: &str) -> Result<Option<ShimHostCommand>> {
    shim_host_command_inner(ctx, tool, name, true)
}

/// Inspect the fallback launcher without running its version command.
pub fn shim_host_command_without_probes(
    ctx: &Ctx,
    tool: &str,
    name: &str,
) -> Result<Option<ShimHostCommand>> {
    shim_host_command_inner(ctx, tool, name, false)
}

fn shim_host_command_inner(
    ctx: &Ctx,
    tool: &str,
    name: &str,
    probe: bool,
) -> Result<Option<ShimHostCommand>> {
    let cli_name = format!("osdk{}", std::env::consts::EXE_SUFFIX);
    let cli = on_ambient_path(|dir| {
        let path = dir.join(&cli_name);
        executable(&path).then_some(path)
    })
    .or_else(|| {
        let path = ctx.dirs.data.join("bin").join(cli_name);
        executable(&path).then_some(path)
    });
    let cli = cli.as_deref();
    let Some((launcher, mut script)) = on_ambient_path(|dir| {
        if let Some(path) = shim_host_exe(ctx, dir, name, cli) {
            return Some((path, None::<PathBuf>));
        }
        #[cfg(windows)]
        if tool == "npm" {
            return windows_shim_npm(ctx, dir, name, cli)
                .map(|(launcher, script)| (launcher, Some(script)));
        }
        None
    }) else {
        return Ok(None);
    };
    let bin = launcher.parent().expect("absolute launcher");
    let node = if tool == "npm" {
        // Native npm.cmd looks next to itself for Node before consulting PATH.
        let beside_launcher = script
            .as_ref()
            .and_then(|_| shim_host_exe(ctx, bin, "node", cli));
        let node = beside_launcher
            .or_else(|| on_ambient_path(|dir| shim_host_exe(ctx, dir, "node", cli)))
            .ok_or_else(|| Error::config("npm/npx on PATH requires an eligible Node on PATH"))?;
        Some(node)
    } else {
        None
    };
    let directories: Vec<_> = node
        .iter()
        .map(|node| node.parent().expect("absolute node").to_path_buf())
        .collect();
    let mut bin_dirs = directories.clone();
    bin_dirs.push(bin.to_path_buf());
    let mut env: BTreeMap<_, _> = std::env::vars_os().collect();
    restore_tool_environment(tool, &mut env);
    env.insert("PATH".into(), ambient_path_with(ctx, directories)?);
    env.remove(std::ffi::OsStr::new("OSDK_SHIM_ACTIVE"));
    // A candidate may be a wrapper. Qualification must not recursively
    // start a new fallback probe if that wrapper invokes a shim explicitly.
    let spec = |program: &Path| {
        CommandSpec::new(program)
            .clear_env()
            .envs(env.clone())
            .env(SHIM_HOST_FALLBACK_ENV, "0")
    };
    if probe {
        if let Some(node) = &node {
            probe_version("node", &spec(node).arg("--version"))?;
        }
    }
    let executable = if let Some(entry) = script.take() {
        let node = node.expect("only npm scripts require a launcher");
        #[cfg(windows)]
        let entry = if probe {
            windows_npm_prefix_entry(ctx, &entry, &spec(&node), cli).unwrap_or(entry)
        } else {
            entry
        };
        if probe {
            probe_version(tool, &spec(&node).arg(&entry).arg("--version"))?;
        }
        script = Some(entry);
        node
    } else if tool == "go" && matches!(name, "go" | "gofmt") {
        let go = if name == "go" {
            launcher.clone()
        } else {
            shim_host_exe(ctx, bin, "go", cli)
                .ok_or_else(|| Error::config("gofmt on PATH requires a Go executable beside it"))?
        };
        if probe {
            probe_version(tool, &spec(&go).arg("version"))?;
        }
        launcher
    } else {
        if probe && matches!((tool, name), ("node", "node") | ("npm", "npm" | "npx")) {
            probe_version(tool, &spec(&launcher).arg("--version"))?;
        }
        launcher
    };
    Ok(Some(ShimHostCommand {
        bin_dirs,
        executable,
        script,
        env,
    }))
}

#[cfg(windows)]
fn windows_shim_npm(
    ctx: &Ctx,
    dir: &Path,
    name: &str,
    cli: Option<&Path>,
) -> Option<(PathBuf, PathBuf)> {
    let launcher = dir.join(format!("{name}.cmd"));
    let entry = format!("node_modules\\npm\\bin\\{name}-cli.js");
    let script = dir.join(&entry);
    if !launcher.is_file()
        || !script.is_file()
        || !shim_host_file(ctx, &launcher, cli)
        || !shim_host_file(ctx, &script, cli)
    {
        return None;
    }
    // The Windows distribution places the CLI at node_modules/npm/bin/{name}-cli.js
    // relative to the .cmd launcher's directory.
    // Check that layout, then use Node directly so cmd cannot reinterpret argv
    // or resolve an interpreter from the working directory.
    let mut bytes = Vec::new();
    std::fs::File::open(&launcher)
        .ok()?
        .take(4096)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    (text.contains(&entry) && text.contains("%*")).then_some((launcher, script))
}

#[cfg(windows)]
fn windows_npm_prefix_entry(
    ctx: &Ctx,
    bundled: &Path,
    node: &CommandSpec,
    cli: Option<&Path>,
) -> Option<PathBuf> {
    // Current npm.cmd/npx.cmd prefer a native prefix's npm over their bundled
    // npm. Ask the same bundled helper with the restored native environment.
    let helper = bundled.with_file_name("npm-prefix.js");
    if !helper.is_file() || !shim_host_file(ctx, &helper, cli) {
        return None;
    }
    let output = bounded_probe(&node.clone().arg(helper))?;
    let text = std::str::from_utf8(&output.stdout).ok()?.trim();
    let prefix = Path::new(text);
    if !prefix.is_absolute() {
        return None;
    }
    let entry = prefix
        .join("node_modules/npm/bin")
        .join(bundled.file_name()?);
    (entry.is_file() && shim_host_file(ctx, &entry, cli)).then_some(entry)
}

fn restore_tool_environment(tool: &str, env: &mut BTreeMap<OsString, OsString>) {
    // Forced locations are activation outputs. Restore the user's original
    // value or absence, while retaining their native cache policy.
    let keys = crate::persistent_env::forced_var_names(tool)
        .iter()
        .copied()
        .chain(adapter(tool).and_then(|(_, home)| home));
    for key in keys {
        env.remove(std::ffi::OsStr::new(key));
        if let Some(value) = original_env(key) {
            env.insert(key.into(), value);
        }
    }
}

impl SystemTarget {
    pub fn bin_dir(&self) -> &Path {
        self.executable.parent().expect("absolute executable")
    }

    /// Restore only this adapter's locator; unrelated native/cache policy stays
    /// intact. Callers launch with env_clear + this complete environment so a
    /// stale osdk locator can actually be removed, not merely left unset here.
    pub fn environment(
        &self,
        overrides: &BTreeMap<String, String>,
    ) -> BTreeMap<OsString, OsString> {
        let mut env: BTreeMap<_, _> = std::env::vars_os().collect();
        self.restore_environment(&mut env);
        env.extend(
            overrides
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        env.extend(
            self.env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        env
    }

    pub fn restore_environment(&self, env: &mut BTreeMap<OsString, OsString>) {
        restore_tool_environment(&self.tool, env);
        env.extend(
            self.env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
    }

    pub fn command_names(&self) -> &[&str] {
        match self.tool.as_str() {
            "python" => &["python", "python3", "pip", "pip3"],
            "node" => &["node", "npm", "npx"],
            "npm" => &["npm", "npx"],
            "pnpm" => &["pnpm", "pnpx"],
            "yarn" => &["yarn", "yarnpkg"],
            "go" => &["go", "gofmt"],
            "java" => &["java", "javac", "jar", "javadoc", "jshell"],
            "bun" => &["bun", "bunx"],
            "deno" => &["deno"],
            "zig" => &["zig"],
            _ => &[],
        }
    }

    pub fn published_names(&self, ctx: &Ctx) -> Vec<String> {
        self.command_names()
            .iter()
            .filter(|name| !(self.tool == "node" && **name != "node"))
            .filter(|name| self.command(ctx, name).is_ok())
            .map(|name| name.to_string())
            .collect()
    }

    pub fn command(&self, ctx: &Ctx, name: &str) -> Result<PathBuf> {
        if !self.command_names().contains(&name) {
            return Err(Error::config("system target does not own this command"));
        }
        let primary = name == self.tool || (self.tool == "python" && name == "python3");
        let path = if primary {
            Some(self.executable.clone())
        } else {
            find_in(ctx, self.bin_dir(), &[name])
        };
        let path = path.ok_or_else(|| {
            Error::config(format!("system {} has no companion {name}", self.tool))
        })?;
        if !executable(&path)
            || excluded(ctx, &path)
            || (primary
                && (dunce::canonicalize(&path).ok().as_ref() != Some(&self.canonical)
                    || !same_file::Handle::from_path(&path)
                        .is_ok_and(|handle| handle == *self.identity)))
        {
            return Err(Error::config(
                "system executable changed or is no longer eligible",
            ));
        }
        Ok(path)
    }

    pub fn verify(&mut self, ctx: &Ctx, env: &BTreeMap<String, String>) -> Result<()> {
        let path = self.command(ctx, &self.tool)?;
        let flag = if self.tool == "java" {
            "-version"
        } else if matches!(self.tool.as_str(), "go" | "zig") {
            "version"
        } else {
            "--version"
        };
        let spec = CommandSpec::new(path)
            .arg(flag)
            .clear_env()
            .envs(self.environment(env));
        self.version = Some(probe_version(&self.tool, &spec)?);
        if let Some(home) = self.env.get("VIRTUAL_ENV") {
            let spec = CommandSpec::new(&self.executable)
                .args(["-c", "import sys; print(sys.prefix)"])
                .clear_env()
                .envs(self.environment(env));
            match SystemCommandRunner.run_captured(
                &spec,
                CaptureLimits::new(Duration::from_secs(3), 8192, 8192),
            ) {
                CommandOutcome::Exited { status, output }
                    if status.success()
                        && !output.stdout_truncated
                        && matches!((dunce::canonicalize(String::from_utf8_lossy(&output.stdout).trim()), dunce::canonicalize(home)), (Ok(actual), Ok(expected)) if actual == expected) =>
                    {}
                _ => {
                    return Err(Error::config(
                        "VIRTUAL_ENV does not match the selected Python prefix",
                    ))
                }
            }
        }
        Ok(())
    }
}

fn probe_version(tool: &str, spec: &CommandSpec) -> Result<String> {
    let output = bounded_probe(spec)
        .ok_or_else(|| Error::config(format!("system {tool} version probe failed")))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    observed_version(tool, &text)
        .ok_or_else(|| Error::config(format!("system {tool} version identity is unrecognized")))
}

fn bounded_probe(spec: &CommandSpec) -> Option<crate::process::CapturedOutput> {
    let outcome = SystemCommandRunner
        .run_captured(spec, CaptureLimits::new(Duration::from_secs(3), 8192, 8192));
    let CommandOutcome::Exited { status, output } = outcome else {
        return None;
    };
    (status.success() && !output.stdout_truncated && !output.stderr_truncated).then_some(output)
}

// Native banners have small, explicit grammars. Avoid linking a general regex
// engine into the standalone shim merely to parse one bounded version line.
fn observed_version(tool: &str, text: &str) -> Option<String> {
    for line in text.lines().map(str::trim) {
        let raw = match tool {
            "node" => line.strip_prefix('v'),
            "python" => line.strip_prefix("Python "),
            "go" => line.strip_prefix("go version go").and_then(|s| {
                s.split_once(char::is_whitespace)
                    .map(|(version, _)| version)
            }),
            "java" => line
                .strip_prefix("openjdk version \"")
                .or_else(|| line.strip_prefix("java version \""))
                .and_then(|s| s.split_once('"').map(|(version, _)| version)),
            "deno" => line.strip_prefix("deno ").and_then(|s| {
                s.split_once(char::is_whitespace)
                    .map(|(version, _)| version)
            }),
            _ => Some(line),
        };
        let Some(raw) = raw else { continue };
        if matches!(tool, "python" | "go" | "java") {
            let parts: Vec<_> = raw.split('.').collect();
            if parts
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
                || (tool == "python" && parts.len() != 3)
                || (tool == "go" && !(2..=3).contains(&parts.len()))
            {
                continue;
            }
            let mut version = raw.to_owned();
            while version.matches('.').count() < 2 {
                version.push_str(".0");
            }
            return Some(version);
        }
        if semver::Version::parse(raw).is_ok() {
            return Some(raw.to_owned());
        }
    }
    None
}

/// Commands a managed Node directory answers for, whatever else lies beside it.
const NODE_OWNED_COMMANDS: [&str; 4] = ["node", "npm", "npx", "corepack"];
#[cfg(unix)]
const NODE_LAUNCHER_SUFFIXES: &[&str] = &[""];
#[cfg(windows)]
const NODE_LAUNCHER_SUFFIXES: &[&str] = &["", ".exe", ".cmd", ".bat", ".ps1"];

/// Child PATH order for a process running on a managed Node.
///
/// An unmigrated Node directory still holds launchers from legacy `npm i -g`
/// runs. Prepending it whole let those stale copies shadow explicitly selected
/// tools and osdk's shared npm prefix in every subprocess. Node therefore keeps
/// authority over its own commands through a directory of just those launchers
/// when there is a collision. The ordinary commands in explicit tool bins and
/// the shared npm bin can then precede the full Node directory in both cases.
/// External Node directories are left as they are.
pub fn node_child_path(
    ctx: &Ctx,
    paths: Vec<PathBuf>,
    node_bins: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let mut plan = node_child_path_plan(ctx, paths, node_bins);
    if !plan.launchers.is_empty() {
        plan.paths.insert(
            plan.insert_at,
            node_runtime_bin(&ctx.dirs.cache, &plan.launchers)?,
        );
    }
    Ok(plan.paths)
}

/// The same PATH ordering without publishing the collision-only launcher directory.
/// An embedding host can build an isolated replacement from `launchers` at `insert_at`.
pub struct NodeChildPathPlan {
    pub paths: Vec<PathBuf>,
    pub launchers: Vec<PathBuf>,
    pub insert_at: usize,
}

pub fn node_child_path_plan(
    ctx: &Ctx,
    paths: Vec<PathBuf>,
    node_bins: &[PathBuf],
) -> NodeChildPathPlan {
    let unchanged = |paths| NodeChildPathPlan {
        paths,
        launchers: Vec::new(),
        insert_at: 0,
    };
    let Some(first) = paths.iter().position(|path| node_bins.contains(path)) else {
        return unchanged(paths);
    };
    if !node_bins
        .iter()
        .all(|path| path.starts_with(&ctx.dirs.installs))
    {
        return unchanged(paths);
    }
    let shared = if cfg!(windows) {
        ctx.dirs.npm_global_prefix()
    } else {
        ctx.dirs.npm_global_prefix().join("bin")
    };
    let mut paths = paths;
    let rest = paths.split_off(first);
    let listed = paths.contains(&shared) || rest.contains(&shared);
    paths.retain(|path| path != &shared);
    let (nodes, mut others): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .filter(|path| path != &shared)
        .partition(|path| node_bins.contains(path));
    if listed || shared.is_dir() {
        others.push(shared);
    }
    let launchers: Vec<_> = NODE_OWNED_COMMANDS
        .into_iter()
        .filter(|command| {
            others
                .iter()
                .any(|dir| node_launcher_names(command).any(|name| dir.join(name).is_file()))
        })
        .flat_map(node_launcher_names)
        .filter_map(|name| {
            nodes
                .iter()
                .map(|dir| dir.join(&name))
                .find(|path| path.is_file())
        })
        .collect();
    let insert_at = paths.len();
    paths.extend(others);
    paths.extend(nodes);
    NodeChildPathPlan {
        paths,
        launchers,
        insert_at,
    }
}

fn node_launcher_names(command: &str) -> impl Iterator<Item = String> + '_ {
    NODE_LAUNCHER_SUFFIXES
        .iter()
        .map(move |suffix| format!("{command}{suffix}"))
}

/// Publish the complete directory at once so concurrent launches see the
/// same set of entries. Version-specific paths keep nested processes bound
/// to the runtime that prepared their PATH.
fn node_runtime_bin(cache: &Path, launchers: &[PathBuf]) -> Result<PathBuf> {
    let mut key = DefaultHasher::new();
    launchers.hash(&mut key);
    // Windows native entries may be links to the file itself rather than
    // its pathname. A forced reinstall needs a fresh directory in that case.
    #[cfg(windows)]
    for launcher in launchers
        .iter()
        .filter(|path| path.extension() == Some("exe".as_ref()))
    {
        same_file::Handle::from_path(launcher)?.hash(&mut key);
        std::fs::metadata(launcher)?.modified()?.hash(&mut key);
    }
    let parent = cache.join("node-runtime-path");
    let bin = parent.join(format!("{:016x}", key.finish()));
    if !bin.is_dir() {
        std::fs::create_dir_all(&parent).map_err(|e| Error::io(&parent, e))?;
        let staging = tempfile::tempdir_in(&parent).map_err(|e| Error::io(&parent, e))?;
        link_node_launchers(launchers, staging.path())?;
        if let Err(error) = std::fs::rename(staging.path(), &bin) {
            if !bin.is_dir() {
                return Err(Error::io(&bin, error));
            }
        }
    }
    Ok(bin)
}

#[cfg(unix)]
fn link_node_launchers(launchers: &[PathBuf], bin: &Path) -> Result<()> {
    for source in launchers {
        let entry = bin.join(source.file_name().expect("Node launcher file name"));
        std::os::unix::fs::symlink(source, &entry).map_err(|e| Error::io(&entry, e))?;
    }
    Ok(())
}

#[cfg(windows)]
fn link_node_launchers(launchers: &[PathBuf], bin: &Path) -> Result<()> {
    let mut sources = BTreeMap::new();
    for source in launchers {
        let name = source.file_name().expect("Node launcher file name");
        let entry = bin.join(name);
        let extension = source.extension().and_then(|ext| ext.to_str());
        if extension == Some("exe") {
            std::fs::hard_link(source, &entry)
                .or_else(|_| std::fs::copy(source, &entry).map(|_| ()))
                .map_err(|e| Error::io(&entry, e))?;
            continue;
        }
        // The original script still sees its bundled JS down the junction.
        // The forwarding script only needs ASCII and junctions need no
        // symlink privilege.
        let parent = source.parent().expect("Node launcher directory");
        let next = sources.len();
        let directory = match sources.entry(parent) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let name = format!("source-{next}");
                let link = bin.join(&name);
                crate::fs::create_junction(parent, &link).map_err(|e| Error::io(&link, e))?;
                entry.insert(name)
            }
        };
        let name = name.to_string_lossy();
        let script = match extension {
            Some("cmd" | "bat") => format!("@echo off\r\n\"%~dp0{directory}\\{name}\" %*\r\n"),
            Some("ps1") => format!("& \"$PSScriptRoot\\{directory}\\{name}\" @args\r\n"),
            _ => format!("#!/bin/sh\nexec \"${{0%/*}}/{directory}/{name}\" \"$@\"\n"),
        };
        std::fs::write(&entry, script).map_err(|e| Error::io(&entry, e))?;
    }
    Ok(())
}

fn ambient_path_with(
    ctx: &Ctx,
    directories: impl IntoIterator<Item = PathBuf>,
) -> Result<OsString> {
    let mut paths: Vec<_> = directories.into_iter().collect();
    paths.extend(std::env::split_paths(&ambient_path()).filter(|p| {
        p.is_absolute()
            && ![&ctx.dirs.data, &ctx.dirs.installs, &ctx.dirs.store]
                .iter()
                .any(
                    |root| match (dunce::canonicalize(p), dunce::canonicalize(root)) {
                        (Ok(p), Ok(root)) => p.starts_with(root),
                        _ => p.starts_with(root),
                    },
                )
    }));
    std::env::join_paths(paths).map_err(|_| Error::config("invalid system PATH"))
}

pub fn path_with(ctx: &Ctx, directories: impl IntoIterator<Item = PathBuf>) -> Result<String> {
    ambient_path_with(ctx, directories)?
        .into_string()
        .map_err(|_| Error::config("system PATH must be valid Unicode"))
}

/// Resolve an execution-only runtime dependency without installing anything.
/// Managed dynamic package receipts continue using their recorded runtime path.
pub type RuntimeEnvironment = (Vec<PathBuf>, BTreeMap<String, String>);

pub fn runtime_environment(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
    tool: &str,
) -> Result<RuntimeEnvironment> {
    runtime_environment_inner(ctx, registry, cwd, tool, true)
}

/// Return the selected runtime's installed paths without executing a version probe.
pub fn runtime_environment_without_probes(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
    tool: &str,
) -> Result<RuntimeEnvironment> {
    runtime_environment_inner(ctx, registry, cwd, tool, false)
}

fn runtime_environment_inner(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
    tool: &str,
    probe: bool,
) -> Result<RuntimeEnvironment> {
    let backend = registry.get(tool)?;
    match resolve_inner(ctx, backend.as_ref(), cwd, probe, SelectionScope::Active)?.target {
        Some(ExecutionTarget::System(mut target)) => {
            if probe {
                let mut env = BTreeMap::new();
                env.insert(
                    "PATH".into(),
                    path_with(ctx, [target.bin_dir().to_path_buf()])?,
                );
                target.verify(ctx, &env)?;
            }
            Ok((vec![target.bin_dir().to_path_buf()], target.env))
        }
        Some(ExecutionTarget::Managed(active)) => {
            let installed = backend.list_installed(ctx)?;
            let chosen = active.choose_installed(|candidate| {
                active
                    .expand_alias(&ctx.config, candidate)
                    .ok()
                    .and_then(|candidate| {
                        crate::version::installed_match(
                            ctx,
                            tool,
                            &candidate,
                            active.is_range,
                            &installed,
                        )
                    })
                    .is_some()
            });
            let text = active.expand_alias(&ctx.config, &chosen)?;
            if active.is_range {
                VersionSpec::parse_range(&text)?;
            }
            // The shared matcher, so `java = "temurin-21"` selects within
            // its distribution like everywhere else.
            let version =
                crate::version::installed_match(ctx, tool, &text, active.is_range, &installed)
                    .ok_or_else(|| {
                        Error::config(format!("selected {tool} runtime is not installed"))
                    })?;
            let version = crate::version::ToolVersion::new(tool, &version);
            Ok((
                backend.bin_paths(ctx, &version)?,
                backend.exec_env(ctx, &version)?,
            ))
        }
        None => Err(Error::config(format!(
            "no {tool} runtime selected for system execution"
        ))),
    }
}

/// Both manager paths need the same selected Node and native package root.
/// Doctor must not execute Node or materialize the runtime launcher cache.
pub enum ManagerPurpose {
    Diagnose,
    Execute,
}

pub fn system_package_manager_env(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
    target: &SystemTarget,
    purpose: ManagerPurpose,
) -> Result<BTreeMap<String, String>> {
    let execute = matches!(purpose, ManagerPurpose::Execute);
    let (node_bins, mut env) = runtime_environment_inner(ctx, registry, cwd, "node", execute)?;
    let mut bins = node_bins.clone();
    bins.push(target.bin_dir().to_path_buf());
    if execute {
        bins = node_child_path(ctx, bins, &node_bins)?;
    }
    env.insert("PATH".into(), path_with(ctx, bins)?);
    Ok(env)
}

pub fn jdk_environment(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
) -> Result<Option<RuntimeEnvironment>> {
    jdk_environment_inner(ctx, registry, cwd, true)
}

/// Inspect the selected external JDK without running it.
pub fn jdk_environment_without_probes(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
) -> Result<Option<RuntimeEnvironment>> {
    jdk_environment_inner(ctx, registry, cwd, false)
}

fn jdk_environment_inner(
    ctx: &Ctx,
    registry: &crate::backend::registry::Registry,
    cwd: &Path,
    probe: bool,
) -> Result<Option<RuntimeEnvironment>> {
    if enabled(ctx) {
        let java = registry.get("java")?;
        if resolve_inner(ctx, java.as_ref(), cwd, probe, SelectionScope::Active)?
            .target
            .is_some()
        {
            return runtime_environment_inner(ctx, registry, cwd, "java", probe).map(Some);
        }
    }
    Ok(crate::shim::managed_jdk_env(ctx, registry, cwd).map(|(env, paths)| (paths, env)))
}

pub fn resolve(ctx: &Ctx, backend: &dyn Backend, cwd: &Path) -> Result<Selection> {
    resolve_inner(ctx, backend, cwd, true, SelectionScope::Active)
}

/// Resolve one backend while enumerating the entire directory environment.
/// A command, if supplied, is the executable basename passed to tool-less exec.
pub fn resolve_for_directory(
    ctx: &Ctx,
    registry: &Registry,
    backend: &dyn Backend,
    cwd: &Path,
    command: Option<&str>,
) -> Result<Selection> {
    resolve_inner(
        ctx,
        backend,
        cwd,
        true,
        SelectionScope::Directory { registry, command },
    )
}

/// [`resolve`] with a managed winner as declared, not narrowed to the lock:
/// for gathering what to install or record.
pub fn resolve_declared(ctx: &Ctx, backend: &dyn Backend, cwd: &Path) -> Result<Selection> {
    resolve_inner(ctx, backend, cwd, true, SelectionScope::Declared)
}

/// Ownership reconciliation must not run external executables.
pub fn resolve_without_probes(ctx: &Ctx, backend: &dyn Backend, cwd: &Path) -> Result<Selection> {
    resolve_inner(ctx, backend, cwd, false, SelectionScope::Active)
}

fn resolve_inner(
    ctx: &Ctx,
    backend: &dyn Backend,
    cwd: &Path,
    probes: bool,
    scope: SelectionScope<'_>,
) -> Result<Selection> {
    let resolve = if !matches!(scope, SelectionScope::Declared) {
        crate::version::resolver::resolve_selection
    } else {
        crate::version::resolver::resolve_selection_declared
    };
    let declarations = resolve(backend.id(), cwd, &ctx.config, backend.idiomatic_files())?;
    let mut result = Selection {
        target: declarations.winner.map(ExecutionTarget::Managed),
        evidence: declarations.evidence,
    };
    if !enabled(ctx) || adapter(backend.id()).is_none() {
        return Ok(result);
    }
    let order = ctx.config.settings.precedence.ordered_tool_sources();
    let system_rank = order
        .iter()
        .position(|k| *k == ToolSource::System)
        .expect("enabled");
    let managed_rank = result
        .evidence
        .iter()
        .find(|e| e.status == "winner")
        .and_then(|e| order.iter().position(|k| *k == e.category));
    let wins = managed_rank.is_none_or(|rank| system_rank < rank);
    let strict =
        probes && ctx.config.settings.precedence.tool_conflicts == ToolConflictPolicy::Error;
    if !wins && !strict {
        result.evidence.push(SelectionEvidence {
            tool: backend.id().into(),
            path: None,
            field: "external executable".into(),
            category: ToolSource::System,
            status: "ignored".into(),
            reason: "system discovery skipped: higher priority managed declaration".into(),
        });
        return Ok(result);
    }
    // A conflict check or a competing declaration always needs a real JDK.
    let scope = if strict || result.target.is_some() {
        SelectionScope::Active
    } else {
        scope
    };
    let Some(mut system) = discover(ctx, backend.id(), cwd, scope)? else {
        result.evidence.push(SelectionEvidence {
            tool: backend.id().into(),
            path: None,
            field: "external executable".into(),
            category: ToolSource::System,
            status: "ignored".into(),
            reason: "no eligible system executable".into(),
        });
        return Ok(result);
    };
    if strict {
        let mut probe_env = BTreeMap::new();
        let mut bins = vec![system.bin_dir().to_path_buf()];
        if matches!(backend.id(), "npm" | "pnpm" | "yarn") {
            let registry = crate::backend::registry::Registry::new();
            let (runtime_bins, runtime_env) = runtime_environment(ctx, &registry, cwd, "node")?;
            bins.splice(0..0, runtime_bins);
            probe_env.extend(runtime_env);
        }
        probe_env.insert("PATH".into(), path_with(ctx, bins)?);
        system.verify(ctx, &probe_env)?;
        for declaration in crate::version::resolver::selection::candidates(
            backend.id(),
            cwd,
            &ctx.config,
            backend.idiomatic_files(),
        )?
        .into_iter()
        .filter(|c| !c.ignored && !c.shadowed_layer)
        {
            let spec = ctx
                .config
                .expand_alias(backend.id(), &declaration.active.spec)?;
            let parsed = if declaration.active.is_range {
                VersionSpec::parse_range(&spec)?
            } else {
                VersionSpec::parse(&spec)
            };
            if matches!(
                parsed,
                VersionSpec::Latest | VersionSpec::System | VersionSpec::Lts(_)
            ) || matches!(&parsed, VersionSpec::Exact(s) | VersionSpec::Pinned(s) | VersionSpec::Prefix(s)
                if !s.as_bytes().first().is_some_and(u8::is_ascii_digit))
            {
                return Err(Error::config(
                    "unverifiable system version compatibility with an opaque selector",
                ));
            }
            let versions = [VersionInfo::stable(
                system.version.as_ref().expect("verified"),
            )];
            if crate::version::select_version(&parsed, &versions).is_none() {
                return Err(Error::config(format!(
                    "incompatible system version for {}",
                    backend.id()
                )));
            }
        }
    }
    if wins {
        for e in &mut result.evidence {
            if e.status == "winner" {
                e.status = "shadowed".into();
                e.reason = "lower source priority than system".into();
            }
        }
    }
    result.evidence.push(SelectionEvidence {
        tool: backend.id().into(),
        path: Some(system.executable.clone()),
        field: system.origin.clone(),
        category: ToolSource::System,
        status: if wins { "winner" } else { "shadowed" }.into(),
        reason: if system.version.is_some() {
            "verified external executable"
        } else {
            "external executable; version not probed"
        }
        .into(),
    });
    if wins {
        result.target = Some(ExecutionTarget::System(system));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::observed_version;

    /// Legacy launchers in an unmigrated Node directory sit behind explicit
    /// tools and the shared npm bin, while Node-owned names stay with Node.
    #[test]
    fn node_child_path_puts_shared_and_explicit_bins_before_legacy_node_launchers() {
        use std::path::PathBuf;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
            "OSDK_INSTALL_DIR" => Some(root.join("installs").display().to_string()),
            _ => None,
        })
        .unwrap();
        let ctx = crate::backend::Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };
        let shared = if cfg!(windows) {
            dirs.npm_global_prefix()
        } else {
            dirs.npm_global_prefix().join("bin")
        };
        let launcher = |dir: &std::path::Path, name: &str| {
            std::fs::create_dir_all(dir).unwrap();
            let file = if cfg!(windows) {
                format!("{name}.cmd")
            } else {
                name.to_string()
            };
            std::fs::write(dir.join(file), "").unwrap();
        };
        let node = dirs.installs.join("node/22.1.0/bin");
        let tool = root.join("tool/bin");
        let manager = dirs.installs.join("npm/11.0.0/bin");
        let before = root.join("project/bin");
        launcher(&node, "node");
        launcher(&tool, "tool");
        let owned = |paths: &[&PathBuf]| -> Vec<PathBuf> {
            paths.iter().map(|path| path.to_path_buf()).collect()
        };
        let order = |paths: &[&PathBuf], nodes: &[&PathBuf]| -> Vec<PathBuf> {
            super::node_child_path(&ctx, owned(paths), &owned(nodes)).unwrap()
        };

        // Explicit tools move ahead and earlier entries keep their place.
        assert_eq!(
            order(&[&before, &node, &tool, &manager], &[&node]),
            owned(&[&before, &tool, &manager, &node])
        );
        // An empty shared directory adds an entry that resolves nothing.
        std::fs::create_dir_all(&shared).unwrap();
        assert_eq!(order(&[&node], &[&node]), owned(&[&shared, &node]));
        launcher(&shared, "codex");
        assert_eq!(
            order(&[&node, &tool], &[&node]),
            owned(&[&tool, &shared, &node])
        );
        // Already listed (a shared global command): moved, not duplicated.
        assert_eq!(order(&[&node, &shared], &[&node]), owned(&[&shared, &node]));
        assert_eq!(order(&[&shared, &node], &[&node]), owned(&[&shared, &node]));
        // Collisions protect just the selected runtime launchers before the
        // explicit tool and shared bins. Neither bin loses its priority.
        launcher(&node, "npm");
        launcher(&node, "codex");
        launcher(&manager, "npm");
        launcher(&shared, "node");
        let paths = order(&[&before, &node, &tool, &manager], &[&node]);
        assert_eq!(paths[0], before);
        assert_eq!(paths[2..], owned(&[&tool, &manager, &shared, &node]));
        let runtime_bin = &paths[1];
        assert!(runtime_bin.starts_with(&dirs.cache));
        for name in ["node", "npm"]
            .into_iter()
            .flat_map(super::node_launcher_names)
            .filter(|name| node.join(name).is_file())
        {
            assert!(runtime_bin.join(name).is_file());
        }
        let files = std::fs::read_dir(runtime_bin)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .count();
        assert_eq!(files, 2);
        assert_eq!(order(&[&before, &node, &tool, &manager], &[&node]), paths);
        // Without Node, or with a Node outside osdk's installs, nothing moves.
        assert_eq!(order(&[&tool, &manager], &[]), owned(&[&tool, &manager]));
        let external = root.join("usr/bin");
        assert_eq!(
            order(&[&external, &tool], &[&external]),
            owned(&[&external, &tool])
        );
    }

    #[test]
    fn ambient_path_removes_only_the_recorded_segment() {
        use std::ffi::OsStr;

        let (user, shim, tool, base, tail) = if cfg!(windows) {
            (
                r"C:\venv\Scripts",
                r"C:\osdk\shims",
                r"C:\osdk\go\bin",
                r"C:\Windows",
                r"D:\extra",
            )
        } else {
            (
                "/venv/bin",
                "/osdk/shims",
                "/osdk/go/bin",
                "/usr/bin",
                "/extra",
            )
        };
        // The first full match was supplied by the user, the second by the
        // hook. The two extra shim entries are independent of both.
        let path = std::env::join_paths([user, shim, tool, base, shim, tool, shim, tail, shim, ""])
            .unwrap();
        let recorded = std::env::join_paths([shim, tool]).unwrap();
        let expected =
            std::env::join_paths([user, shim, tool, base, shim, tail, shim, ""]).unwrap();
        let remove = |mark: Option<&str>| {
            super::without_added_entries(&path, &recorded, mark.map(OsStr::new), None)
        };
        assert_eq!(remove(Some("2/2")), expected);
        let legacy = std::env::join_paths([user, base, shim, tool, shim, tail, shim, ""]).unwrap();
        assert_eq!(remove(None), legacy);
        for invalid in ["", "bad", "1/1", "3/2", "0/2", "01/2", "+1/2", "1/2/2"] {
            assert_eq!(remove(Some(invalid)), path, "{invalid}");
        }
        assert_eq!(
            super::without_added_entries(&path, OsStr::new(""), None, None),
            path
        );
        let partial = std::env::join_paths([shim, base, tool]).unwrap();
        assert_eq!(
            super::without_added_entries(&partial, &recorded, Some(OsStr::new("1/1")), None),
            partial
        );
    }

    #[test]
    fn ambient_path_counts_overlapping_matches() {
        use std::ffi::OsStr;

        let path = std::env::join_paths(["a", "a", "a", "tail"]).unwrap();
        let added = std::env::join_paths(["a", "a"]).unwrap();
        let remove =
            |marker| super::without_added_entries(&path, &added, Some(OsStr::new(marker)), None);
        assert_eq!(remove("2/2"), std::env::join_paths(["a", "tail"]).unwrap());
        assert_eq!(remove("1/1"), path);
    }

    #[cfg(unix)]
    #[test]
    fn ambient_path_compares_unix_entries_exactly() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = OsStr::from_bytes(b"/BIN:/bin:/bin/:/bin\\:/\xff:/\xfe::");
        assert_eq!(
            super::without_added_entries(path, OsStr::new("/bin"), Some(OsStr::new("1/1")), None),
            OsStr::from_bytes(b"/BIN:/bin/:/bin\\:/\xff:/\xfe::")
        );
        assert_eq!(
            super::without_added_entries(path, OsStr::from_bytes(b"/\xfe"), None, None),
            OsStr::from_bytes(b"/BIN:/bin:/bin/:/bin\\:/\xff::")
        );
    }

    /// A native child of Git Bash receives the unconverted bookkeeping
    /// variable alongside Windows PATH, including any user-owned aliases.
    #[cfg(windows)]
    #[test]
    fn ambient_path_understands_git_bash_spelling_of_added_entries() {
        use std::ffi::OsStr;

        let path = OsStr::new(
            r#"C:\venv\Scripts;"C:\OSDK\Node\bin";d:/tools;"C:\name;with;semicolons";C:/Osdk/Node/bin;D:\tools;"#,
        );
        let recorded = OsStr::new("/c/osdk/node/bin:/d/tools");
        let kept = super::without_added_entries(path, recorded, Some(OsStr::new("2/2")), None);
        assert_eq!(
            kept,
            OsStr::new(r#"C:\venv\Scripts;"C:\OSDK\Node\bin";d:/tools;"C:\name;with;semicolons";"#)
        );
    }

    #[cfg(windows)]
    #[test]
    fn ambient_path_restores_zsh_entries_with_msys_anchors() {
        use std::ffi::OsStr;

        let path = OsStr::new(r"C:\OSDK\shims;D:\Go\bin;C:\Right;D:\tail");
        let added = OsStr::new("/c/osdk/shims:/d/go/bin");
        let moved = OsStr::new("alr:/c/left:/c/right:/c/OSDK/shims:");
        let remove = |marker: Option<&str>| {
            super::without_added_entries(path, added, marker.map(OsStr::new), Some(moved))
        };
        assert_eq!(
            remove(Some("1/1")),
            OsStr::new(r"C:\OSDK\shims;C:\Right;D:\tail")
        );
        assert_eq!(remove(Some("1/2")), path);
        assert_eq!(remove(None), OsStr::new(r"C:\Right;D:\tail"));
    }

    // Zsh collapsed the second `middle` at activation. It returns only while
    // a copy is still on PATH; the displaced shim always returns.
    #[cfg(unix)]
    #[test]
    fn ambient_path_keeps_a_collapsed_directory_deleted_after_activation() {
        use std::ffi::OsStr;

        let added = OsStr::new("/shims:/go/bin");
        let moved = OsStr::new("alr:/left:/middle:/shims:al:/right::/middle:");
        let remove = |path: &str, moved| {
            super::without_added_entries(OsStr::new(path), added, Some(OsStr::new("1/1")), moved)
        };
        assert_eq!(
            remove("/shims:/go/bin:/left:/right", Some(moved)),
            OsStr::new("/left:/shims:/right")
        );
        assert_eq!(
            remove("/shims:/go/bin:/left:/middle:/right", Some(moved)),
            OsStr::new("/left:/shims:/middle:/right:/middle")
        );
    }

    #[cfg(windows)]
    #[test]
    fn ambient_path_keeps_a_collapsed_directory_deleted_after_activation() {
        use std::ffi::OsStr;

        let added = OsStr::new("/c/shims:/c/go/bin");
        let moved = OsStr::new("alr:/c/left:/c/middle:/c/shims:al:/c/right::/c/middle:");
        let remove = |path: &str| {
            super::without_added_entries(
                OsStr::new(path),
                added,
                Some(OsStr::new("1/1")),
                Some(moved),
            )
        };
        assert_eq!(
            remove(r"C:\shims;C:\go\bin;C:\left;C:\right"),
            OsStr::new(r"C:\left;C:\shims;C:\right")
        );
        assert_eq!(
            remove(r"C:\shims;C:\go\bin;C:\left;C:\middle;C:\right"),
            OsStr::new(r"C:\left;C:\shims;C:\middle;C:\right;C:\middle")
        );
    }

    #[cfg(windows)]
    #[test]
    fn unselected_windows_npm_requires_cli_under_node_modules_npm_bin() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dirs = crate::dirs::Dirs {
            data: root.join("data"),
            installs: root.join("installs"),
            store: root.join("store"),
            config: root.join("config"),
            cache: root.join("cache"),
        };
        let ctx = crate::backend::Ctx {
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            dirs,
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: crate::http::client().unwrap(),
            show_progress: false,
        };
        let dir = root.join("node with spaces 和中文");
        let cli = dir.join("node_modules/npm/bin");
        std::fs::create_dir_all(&cli).unwrap();
        for name in ["npm", "npx"] {
            let wrapper = dir.join(format!("{name}.cmd"));
            let script = cli.join(format!("{name}-cli.js"));
            let native = format!(
                "@ECHO OFF\r\n\"%~dp0\\node.exe\" \"%~dp0\\node_modules\\npm\\bin\\{name}-cli.js\" %*\r\n"
            );
            std::fs::write(&wrapper, &native).unwrap();
            assert!(super::windows_shim_npm(&ctx, &dir, name, None).is_none());
            std::fs::write(&script, "console.log('11.0.0')").unwrap();
            assert_eq!(
                super::windows_shim_npm(&ctx, &dir, name, None),
                Some((wrapper.clone(), script.clone()))
            );
            assert!(super::find_in(&ctx, &dir, &[name]).is_none());
            std::fs::write(&wrapper, "@echo off\r\necho arbitrary wrapper\r\n").unwrap();
            assert!(super::windows_shim_npm(&ctx, &dir, name, None).is_none());
            std::fs::write(&wrapper, native + "rem osdk-shim\r\n").unwrap();
            assert!(super::windows_shim_npm(&ctx, &dir, name, None).is_none());
        }
    }

    #[test]
    fn native_banners_preserve_identity_and_reject_unsupported_formats() {
        for (tool, banner, expected) in [
            ("node", "v22.3.0\n", Some("22.3.0")),
            ("node", "Python 22.3.0", None),
            ("node", "v22.3.0 trailing", None),
            ("python", "Python 3.13.5", Some("3.13.5")),
            ("python", "Python 3.14.0rc1", None),
            ("go", "go version go1.24 linux/amd64", Some("1.24.0")),
            (
                "java",
                "openjdk version \"21.0.2\" 2024-01-16",
                Some("21.0.2"),
            ),
            ("java", "java version \"1.8.0_432\"", None),
            ("java", "openjdk version \"21..2\"", None),
            ("deno", "deno 2.2.3 (stable, release)", Some("2.2.3")),
            ("pnpm", "10.2.0", Some("10.2.0")),
            ("pnpm", "pnpm unknown", None),
        ] {
            assert_eq!(
                observed_version(tool, banner).as_deref(),
                expected,
                "{tool}: {banner}"
            );
        }
    }
}
