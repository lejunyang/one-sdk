//! Read-only diagnosis of npm/pnpm global packages whose install-time scripts
//! may not have run.
//!
//! Two facts are deliberately kept apart:
//!
//! * whether the package *declares* `preinstall`/`install`/`postinstall`
//!   scripts, and whether the effective manager policy allowed them, and
//! * whether the files the package installed look usable.
//!
//! A blocked policy does not prove the install failed (the manager may exit 0
//! and only warn), and a missing artifact does not prove scripts were blocked.
//! The diagnosis reports each observation and never runs package code, edits a
//! config file, or prints credentials.
//!
//! The same report drives the post-command hint in `osdk-shim` and `osdk
//! doctor`; both pass the manager and configuration context that was actually
//! used, so project-level rules are never applied to a global install.

pub mod native_context;
pub mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crate::backend::npm_package::InstallScriptKind;
use crate::backend::npm_package::{
    manifest_bin_entries, scan_node_modules, InstalledNpmPackage, InstalledNpmPackageError,
    InstalledNpmPackageResult,
};
use crate::dirs::Dirs;
use crate::inventory::read_stable_regular_file;
use crate::package_registry::PackageManager;

const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
/// Config files are usually tiny; refuse to load an unbounded file.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Hash at most this much of a bin target. Enough to tell a shell-script
/// placeholder from a native binary without hashing a multi-hundred-MB tool.
const MAX_BIN_HASH_BYTES: u64 = 1024 * 1024;
/// Bounded depth for the pnpm global layout walk.
const MAX_PNPM_SCAN_DEPTH: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlobalManagerKind {
    Npm,
    Pnpm,
}

impl GlobalManagerKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
        }
    }

    fn from_owner(owner: &str) -> Option<Self> {
        match owner {
            "npm" => Some(Self::Npm),
            "pnpm" => Some(Self::Pnpm),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GlobalManagerIdentity {
    pub kind: GlobalManagerKind,
    /// Version of the manager that actually ran, when it could be read from the
    /// manager's own install metadata. `None` means unknown, not "old".
    pub version: Option<String>,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalInvocationKind {
    Install,
    Update,
    Remove,
    Other,
}

#[derive(Debug, Clone)]
pub struct GlobalInvocation {
    pub kind: GlobalInvocationKind,
    pub global: bool,
    pub packages: Vec<String>,
    pub dry_run: bool,
    /// The original argv, kept in memory only so config flags such as
    /// `--userconfig` and `--allow-scripts` can be resolved. Never persisted.
    pub config_args: Vec<String>,
}

impl GlobalInvocation {
    /// Whether this invocation can leave a newly installed or refreshed global
    /// package behind.
    pub fn installs_globally(&self) -> bool {
        self.global
            && !self.dry_run
            && matches!(
                self.kind,
                GlobalInvocationKind::Install | GlobalInvocationKind::Update
            )
    }
}

#[derive(Debug, Clone)]
pub enum GlobalPackageLayout {
    NpmPrefix {
        prefix: PathBuf,
    },
    PnpmHome {
        home: PathBuf,
    },
    /// An explicit native pnpm global-dir, independent of PNPM_HOME.
    PnpmGlobalDir {
        directory: PathBuf,
    },
}

impl GlobalPackageLayout {
    pub fn root(&self) -> &Path {
        match self {
            Self::NpmPrefix { prefix } => prefix,
            Self::PnpmHome { home } => home,
            Self::PnpmGlobalDir { directory } => directory,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GlobalDiagnosticContext {
    pub manager: GlobalManagerIdentity,
    pub invocation: GlobalInvocation,
    pub cwd: PathBuf,
    /// The complete child environment: inherited environment plus the exact
    /// overrides osdk passed to the package manager.
    pub child_env: BTreeMap<String, String>,
    pub layout: GlobalPackageLayout,
}

impl GlobalDiagnosticContext {
    pub fn from_owner(
        owner: &str,
        executable: &Path,
        args: &[String],
        child_env: BTreeMap<String, String>,
        cwd: &Path,
        layout: GlobalPackageLayout,
    ) -> Option<Self> {
        let kind = GlobalManagerKind::from_owner(owner)?;
        Some(Self::with_config(kind, executable, args, child_env, cwd, layout).0)
    }

    // Native managers need these same layers to locate their global directory.
    // Keep the explicit-flag fast path for managed managers.
    fn with_config(
        kind: GlobalManagerKind,
        executable: &Path,
        args: &[String],
        child_env: BTreeMap<String, String>,
        cwd: &Path,
        layout: GlobalPackageLayout,
    ) -> (Self, Option<ConfigSet>) {
        let version = manager_version_from_executable(executable, kind);
        let invocation = classify_invocation(kind, args, &child_env);
        let mut context = Self {
            manager: GlobalManagerIdentity {
                kind,
                version,
                executable: executable.to_path_buf(),
            },
            invocation,
            cwd: cwd.to_path_buf(),
            child_env,
            layout,
        };
        // Both managed and native managers use the same effective global mode.
        // Keep explicit CLI/environment choices, including --no-global, ahead
        // of the user/global/builtin configuration layers.
        if global_from_options(&parse_cli_values(args, kind), &context.child_env).is_some() {
            return (context, None);
        }
        let config = config_layers(&context);
        context.invocation.global =
            lookup_bool(&config.layers, "global").is_some_and(|(global, _)| global);
        (context, Some(config))
    }
}

/// Which packages a call wants to inspect.
#[derive(Debug, Clone, Default)]
pub struct GlobalPackageScope {
    /// Install keys (`name` or `@scope/name`) to inspect. `None` means every
    /// package in the layout.
    pub names: Option<BTreeSet<String>>,
}

impl GlobalPackageScope {
    pub fn all() -> Self {
        Self { names: None }
    }

    pub fn named(names: impl IntoIterator<Item = String>) -> Self {
        let names: BTreeSet<String> = names.into_iter().collect();
        Self {
            names: if names.is_empty() { None } else { Some(names) },
        }
    }

    pub fn includes(&self, install_key: &str) -> bool {
        self.names
            .as_ref()
            .is_none_or(|names| names.contains(install_key))
    }

    /// Derive the packages worth inspecting from an invocation.
    ///
    /// Registry specs (`pkg`, `pkg@1`, `@scope/pkg@1`) narrow the scan to those
    /// install keys. A path, URL, git spec, or alias target cannot be mapped to
    /// an install key safely, so the whole layout is inspected instead.
    pub fn from_invocation(invocation: &GlobalInvocation) -> Self {
        if invocation.packages.is_empty() {
            return Self::all();
        }
        let mut names = BTreeSet::new();
        for target in &invocation.packages {
            match parse_install_key(target) {
                Some(name) => {
                    names.insert(name);
                }
                None => return Self::all(),
            }
        }
        Self::named(names)
    }
}

/// Extract `name` from a registry-style package spec. Returns `None` for
/// anything whose install key is not the requested name.
fn parse_install_key(target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty()
        || target.starts_with('.')
        || target.starts_with('/')
        || target.starts_with('~')
        || target.contains("://")
        || target.contains('\\')
        || target.starts_with("file:")
        || target.starts_with("link:")
        || target.starts_with("git")
        || target.starts_with("github:")
        || target.starts_with("npm:")
    {
        return None;
    }
    let (name, _version) = split_package_spec(target);
    if name.is_empty() || name.contains(' ') {
        return None;
    }
    Some(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalBinState {
    Present,
    Missing,
    /// A file named `*.exe` whose content is a shell script. This is the
    /// Windows failure mode where a placeholder script is reported as an
    /// incompatible executable.
    ExeShellText,
    Unreadable,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct GlobalBinObservation {
    pub command: String,
    pub target: PathBuf,
    pub state: GlobalBinState,
    /// Stable fingerprint of the observation, safe to persist.
    pub observation_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalPolicySource {
    Cli,
    Environment,
    UserConfig(PathBuf),
    GlobalConfig(PathBuf),
    BuiltinConfig(PathBuf),
    Default,
    /// The build policy recorded by osdk's own isolated global install. Its
    /// empty npmrc files and CLI flags are not reproducible from the user's
    /// native configuration, so this is the only honest source for it.
    OsdkInstall,
}

impl GlobalPolicySource {
    pub fn describe(&self) -> String {
        match self {
            Self::Cli => crate::t!("global.scripts.source_cli"),
            Self::Environment => crate::t!("global.scripts.source_env"),
            Self::UserConfig(path) | Self::GlobalConfig(path) | Self::BuiltinConfig(path) => {
                // Render Windows paths consistently even when inspecting them
                // on another platform. File access keeps the original path.
                let display = path.display().to_string();
                match display.strip_prefix(r"\\?\") {
                    Some(verbatim) => match verbatim.strip_prefix(r"UNC\") {
                        Some(share) => format!(r"\\{share}"),
                        None => verbatim.to_string(),
                    },
                    None => display,
                }
            }
            Self::Default => crate::t!("global.scripts.source_default"),
            Self::OsdkInstall => crate::t!("global.scripts.source_osdk"),
        }
    }

    fn fingerprint(&self) -> String {
        match self {
            Self::Cli => "cli".into(),
            Self::Environment => "env".into(),
            Self::UserConfig(path) => format!("user:{}", path.display()),
            Self::GlobalConfig(path) => format!("global:{}", path.display()),
            Self::BuiltinConfig(path) => format!("builtin:{}", path.display()),
            Self::Default => "default".into(),
            Self::OsdkInstall => "osdk".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalBlockReason {
    IgnoreScripts,
    NotAllowListed,
    BuildsNotApproved,
    UnsupportedManagerVersion,
}

impl GlobalBlockReason {
    pub fn describe(&self) -> String {
        match self {
            Self::IgnoreScripts => crate::t!("global.scripts.reason_ignore"),
            Self::NotAllowListed => crate::t!("global.scripts.reason_not_listed"),
            Self::BuildsNotApproved => crate::t!("global.scripts.reason_not_approved"),
            Self::UnsupportedManagerVersion => crate::t!("global.scripts.reason_version"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum GlobalScriptPolicy {
    Allowed {
        source: GlobalPolicySource,
    },
    Blocked {
        reason: GlobalBlockReason,
        source: GlobalPolicySource,
    },
    Unknown {
        reason: String,
        locations: Vec<PathBuf>,
    },
}

impl GlobalScriptPolicy {
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked { .. })
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown { .. })
    }

    fn fingerprint(&self) -> String {
        match self {
            Self::Allowed { source } => format!("allowed:{}", source.fingerprint()),
            Self::Blocked { reason, source } => {
                format!("blocked:{reason:?}:{}", source.fingerprint())
            }
            Self::Unknown { reason, .. } => format!("unknown:{reason}"),
        }
    }
}

/// The build policy an osdk-owned global install recorded when it ran. Unlike a
/// native install, its effective policy came from CLI flags and empty isolated
/// npmrc files that cannot be reconstructed from the user's native config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalRequestedPolicy {
    Deny,
    AllowAll,
    Packages(Vec<String>),
    /// The receipt exists but records a policy this build does not understand.
    Unknown(String),
}

impl GlobalRequestedPolicy {
    /// Stable identity written by a validated osdk-owned install.
    pub fn receipt_identity(&self) -> String {
        match self {
            Self::Deny => "deny".into(),
            Self::AllowAll => "allow-all".into(),
            Self::Packages(packages) => format!("packages:{}", packages.join(",")),
            Self::Unknown(_) => unreachable!("unknown build policies only come from receipts"),
        }
    }

    /// Read a recorded policy; old or future values retain an unknown reason.
    pub fn from_receipt(raw: &str) -> Self {
        let raw = raw.trim();
        if raw.eq_ignore_ascii_case("deny") {
            return Self::Deny;
        }
        if raw.eq_ignore_ascii_case("allow-all") {
            return Self::AllowAll;
        }
        if let Some(rest) = raw.strip_prefix("packages:") {
            let entries: Vec<String> = rest
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_string)
                .collect();
            if !entries.is_empty() {
                return Self::Packages(entries);
            }
        }
        Self::Unknown(format!("unrecognized build policy `{raw}`"))
    }
}

/// Identity of an osdk-owned global install, paired with its recorded policy.
#[derive(Debug, Clone)]
pub struct OsdkInstallPolicy {
    /// The dynamic tool id, for example `npm:@scope/pkg`.
    pub tool: String,
    pub requested: GlobalRequestedPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalPackageSource {
    Registry,
    /// A local tarball or directory (`file:`/`directory:`), including the
    /// npm 12 `matchFileOrDir` identity.
    Local,
    Link,
    /// A non-registry tarball URL such as `https://example.com/pkg.tgz`.
    Remote,
    Alias,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct GlobalPackageIdentity {
    pub install_key: String,
    pub display_name: String,
    pub version: Option<String>,
    /// The resolved source npm itself records (`.package-lock.json`
    /// `resolved`, or a link target) when known. npm 12 matches
    /// `allow-scripts` entries against this, never against the manifest name.
    pub resolved_identity: Option<String>,
    pub source: GlobalPackageSource,
    pub root: PathBuf,
}

impl GlobalPackageIdentity {
    pub fn spec(&self) -> String {
        match &self.version {
            Some(version) => format!("{}@{}", self.display_name, version),
            None => self.display_name.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum GlobalRemedy {
    /// Point at the effective native config layer and the entries it would need.
    ///
    /// `reinstall` is the exact target to pass to the same global install
    /// command when the package's registry identity is known. For a link,
    /// alias, local or remote tarball, or unknown source it is `None`: the user must add
    /// the allow flag to the original install command instead, because
    /// substituting a registry spec would install a different package.
    NativePolicy {
        manager: GlobalManagerKind,
        location: GlobalPolicySource,
        entries: Vec<String>,
        reinstall: Option<String>,
    },
    /// The npm source is unverified: keep the original install command and
    /// ask the user to verify its permission identity before adding a rule.
    NpmAllowUnverifiedSource,
    /// Reinstall the same registry identity.
    NativeReinstall {
        manager: GlobalManagerKind,
        spec: String,
    },
    /// Reinstall through the original non-registry source; osdk cannot invent a
    /// registry spec for a link, alias, local tarball, or non-registry remote tarball.
    ReinstallOriginalSource { package: String },
    /// Reinstall an osdk-owned global install through osdk itself. Its isolated
    /// configuration never reads the user's npmrc, so a native `npm config set`
    /// would not change what this install does.
    OsdkReinstall {
        tool: String,
        options: BTreeMap<String, String>,
    },
    /// Read the listed files/commands to finish the diagnosis.
    Inspect {
        locations: Vec<PathBuf>,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct GlobalPackageDiagnostic {
    pub package: GlobalPackageIdentity,
    pub scripts: Vec<InstallScriptKind>,
    pub policy: GlobalScriptPolicy,
    pub artifacts: Vec<GlobalBinObservation>,
    pub remedies: Vec<GlobalRemedy>,
    pub observation_key: String,
}

impl GlobalPackageDiagnostic {
    /// Whether the diagnosis has something worth telling the user.
    pub fn has_problem(&self) -> bool {
        if self.scripts.is_empty() {
            // Without a declared install script there is nothing for the policy
            // to block; a missing bin target is still reported below.
            return self.artifacts.iter().any(artifact_anomaly);
        }
        if self.policy.is_blocked() || self.policy.is_unknown() {
            return true;
        }
        self.artifacts.iter().any(artifact_anomaly)
    }
}

fn artifact_anomaly(observation: &GlobalBinObservation) -> bool {
    matches!(
        observation.state,
        GlobalBinState::Missing | GlobalBinState::ExeShellText | GlobalBinState::Unreadable
    )
}

#[derive(Debug, Clone)]
pub struct GlobalDiagnosticReport {
    pub packages: Vec<GlobalPackageDiagnostic>,
    /// Packages whose manifest could not be read. Reported as unknown rather
    /// than silently dropped.
    pub unknowns: Vec<String>,
}

/// Inspect every package selected by `scope` under the context's layout.
///
/// This never executes package code and never fails as a whole: a broken
/// manifest is recorded in `unknowns` and the remaining packages are still
/// inspected.
pub fn inspect_global_packages(
    context: &GlobalDiagnosticContext,
    scope: &GlobalPackageScope,
) -> GlobalDiagnosticReport {
    inspect_with(context, scope, None)
}

/// Inspect packages that osdk itself installed globally, using the build policy
/// recorded in their install receipt.
///
/// This never re-derives the policy from the user's native configuration: an
/// osdk-owned install ran with empty isolated npmrc files and explicit flags, so
/// `~/.npmrc` has no bearing on what it did. Artifacts are observed exactly as
/// for a native install.
pub fn inspect_osdk_global_packages(
    context: &GlobalDiagnosticContext,
    policy: &OsdkInstallPolicy,
    scope: &GlobalPackageScope,
) -> GlobalDiagnosticReport {
    inspect_with(context, scope, Some(policy))
}

fn inspect_with(
    context: &GlobalDiagnosticContext,
    scope: &GlobalPackageScope,
    osdk: Option<&OsdkInstallPolicy>,
) -> GlobalDiagnosticReport {
    let mut packages = Vec::new();
    let mut unknowns = Vec::new();
    for entry in installed_packages(&context.layout) {
        match entry {
            Ok(package) if scope.includes(&package.install_key) => {
                packages.push(inspect_package(context, &package, osdk));
            }
            Err(error) if error.install_key.is_empty() || scope.includes(&error.install_key) => {
                unknowns.push(format!(
                    "{} at {}: {}",
                    error.install_key,
                    error.root.display(),
                    error.error
                ));
            }
            _ => {}
        }
    }
    packages.sort_by(|left, right| left.package.install_key.cmp(&right.package.install_key));
    GlobalDiagnosticReport { packages, unknowns }
}

#[derive(Debug, Clone)]
struct PackageRoot {
    install_key: String,
    root: PathBuf,
}

// Source capture still consumes path-only records. Its enumeration shares the
// same inventory, including paths whose manifests could not be decoded.
fn package_roots(layout: &GlobalPackageLayout) -> Vec<PackageRoot> {
    installed_packages(layout)
        .into_iter()
        .filter(|entry| !matches!(entry, Err(error) if error.install_key.is_empty()))
        .map(|entry| {
            let (install_key, root) = match entry {
                Ok(package) => (package.install_key, package.root),
                Err(error) => (error.install_key, error.root),
            };
            PackageRoot { install_key, root }
        })
        .collect()
}

fn installed_packages(layout: &GlobalPackageLayout) -> Vec<InstalledNpmPackageResult> {
    let mut modules = Vec::new();
    match layout {
        GlobalPackageLayout::NpmPrefix { prefix } => {
            modules.push(prefix.join(if cfg!(windows) {
                "node_modules"
            } else {
                "lib/node_modules"
            }));
        }
        GlobalPackageLayout::PnpmHome { home }
        | GlobalPackageLayout::PnpmGlobalDir { directory: home } => {
            collect_node_modules(home, 0, &mut modules);
        }
    }
    let mut packages = Vec::new();
    for modules in modules {
        match scan_node_modules(&modules) {
            Ok(entries) => packages.extend(entries),
            Err(error) => packages.push(Err(Box::new(InstalledNpmPackageError {
                install_key: String::new(),
                root: modules,
                error,
            }))),
        }
    }
    fn location(package: &InstalledNpmPackageResult) -> (&str, &Path) {
        match package {
            Ok(package) => (&package.install_key, &package.root),
            Err(error) => (&error.install_key, &error.root),
        }
    }
    // pnpm itself is a tool, rather than a diagnosed global package.
    packages.retain(|package| location(package).0 != "pnpm");
    packages.sort_by(|left, right| location(left).cmp(&location(right)));
    if matches!(
        layout,
        GlobalPackageLayout::PnpmHome { .. } | GlobalPackageLayout::PnpmGlobalDir { .. }
    ) {
        // pnpm exposes each group through a directory and a hash symlink.
        // Deduplicate failures too, retaining aliases and different versions.
        let mut seen = BTreeSet::new();
        packages.retain(|package| {
            let (key, root) = location(package);
            let physical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            seen.insert((key.to_string(), physical))
        });
    } else {
        packages.dedup_by(|left, right| location(left).1 == location(right).1);
    }
    packages
}

fn collect_node_modules(dir: &Path, depth: usize, modules: &mut Vec<PathBuf>) {
    if depth > MAX_PNPM_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "node_modules" {
            modules.push(path);
            continue;
        }
        // The linked packages are exposed by node_modules; avoid the store.
        if name == ".pnpm" || name == "store" {
            continue;
        }
        collect_node_modules(&path, depth + 1, modules);
    }
}

fn inspect_package(
    context: &GlobalDiagnosticContext,
    package: &InstalledNpmPackage,
    osdk: Option<&OsdkInstallPolicy>,
) -> GlobalPackageDiagnostic {
    let root = PackageRoot {
        install_key: package.install_key.clone(),
        root: package.root.clone(),
    };
    let display_name = if package.manifest_name.is_empty() {
        root.install_key.clone()
    } else {
        package.manifest_name.clone()
    };
    let version = if package.version.is_empty() {
        None
    } else {
        Some(package.version.clone())
    };
    let resolved = if context.manager.kind == GlobalManagerKind::Pnpm
        && manager_major(context.manager.version.as_deref()) == Some(11)
    {
        pnpm_file_source(&root, &display_name, &package.version)
            .or_else(|| resolved_source(context, &root))
    } else {
        resolved_source(context, &root)
    };
    let source = detect_source(&root, &package.manifest_name, resolved.as_deref());
    let scripts = package.scripts.clone();
    let artifacts = observe_bin_entries(
        &package.root,
        package
            .bins
            .iter()
            .map(|(name, path)| (name.as_str(), path.as_path())),
    );
    let identity = GlobalPackageIdentity {
        install_key: root.install_key.clone(),
        display_name,
        version: version.clone(),
        resolved_identity: resolved,
        source,
        root: root.root.clone(),
    };
    let policy = resolve_policy(context, &identity, osdk);
    let remedies = remedies(context, &identity, &policy, &artifacts, osdk);
    let mut diagnostic = GlobalPackageDiagnostic {
        package: identity,
        scripts,
        policy,
        artifacts,
        remedies,
        observation_key: String::new(),
    };
    diagnostic.observation_key = fingerprint(context, &diagnostic);
    diagnostic
}

// Source binding already has the manifest bytes for hashing. Decode its bins
// through the shared parser rather than reading the manifest a second time.
fn observe_bins(root: &PackageRoot, manifest: &serde_json::Value) -> Vec<GlobalBinObservation> {
    let name = manifest["name"].as_str().unwrap_or(&root.install_key);
    let bins = manifest_bin_entries(manifest, name).unwrap_or_default();
    observe_bin_entries(
        &root.root,
        bins.iter()
            .map(|(name, path)| (name.as_str(), path.as_path())),
    )
}

fn observe_bin_entries<'a>(
    root: &Path,
    bins: impl Iterator<Item = (&'a str, &'a Path)>,
) -> Vec<GlobalBinObservation> {
    bins.map(|(command, relative)| {
        let path = root.join(relative);
        let state = observe_bin_state(&path);
        let observation_key = bin_fingerprint(command, &path, state);
        GlobalBinObservation {
            command: command.to_string(),
            target: path,
            state,
            observation_key,
        }
    })
    .collect()
}

fn observe_bin_state(path: &Path) -> GlobalBinState {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return GlobalBinState::Missing
        }
        Err(_) => return GlobalBinState::Unreadable,
    };
    if !metadata.is_file() && !metadata.file_type().is_symlink() {
        return GlobalBinState::Unknown;
    }
    // A symlink that resolves to a regular file is a normal pnpm/global link.
    let resolved = std::fs::metadata(path).ok();
    let is_exe_name = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    let bytes = match read_head(path, 512) {
        Ok(bytes) => bytes,
        Err(_) => return GlobalBinState::Unreadable,
    };
    if is_exe_name && bytes.starts_with(b"#!") {
        return GlobalBinState::ExeShellText;
    }
    if bytes.starts_with(b"MZ") || bytes.starts_with(b"\x7fELF") {
        return GlobalBinState::Present;
    }
    if resolved.is_some() || !bytes.is_empty() {
        return GlobalBinState::Present;
    }
    GlobalBinState::Unknown
}

fn read_head(path: &Path, limit: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buffer = vec![0u8; limit];
    let read = file.read(&mut buffer)?;
    buffer.truncate(read);
    Ok(buffer)
}

/// pnpm 11 uses a dependency path for local archives. A package name can
/// deny a build, but cannot grant permission to a non-registry archive.
fn pnpm_file_source(root: &PackageRoot, name: &str, version: &str) -> Option<String> {
    let mut modules = root.root.parent()?;
    if root.install_key.starts_with('@') {
        modules = modules.parent()?;
    }
    let path = modules.parent()?.join("pnpm-lock.yaml");
    let bytes = read_stable_regular_file(&path, MAX_MANIFEST_BYTES).ok()?;
    let lock: serde_yaml::Value = serde_yaml::from_slice(&bytes).ok()?;
    let reference =
        lock["importers"]["."]["dependencies"][&root.install_key]["version"].as_str()?;
    let file = reference.strip_prefix("file:")?;
    // Only suggest a local permission backed by the matching lock entry.
    // Do not copy remote URLs or arbitrary arguments into an allow flag.
    if file.is_empty() || file.contains(['?', '#', ',', '\n', '\r']) || file.contains("://") {
        return None;
    }
    let key = format!("{name}@{reference}");
    let locked = &lock["packages"][&key];
    (locked["version"].as_str() == Some(version)
        && locked["resolution"]["tarball"].as_str() == Some(reference))
    .then(|| reference.to_string())
}

fn pnpm_file_rule(package: &GlobalPackageIdentity) -> Option<String> {
    package
        .resolved_identity
        .as_deref()
        .filter(|value| value.starts_with("file:"))
        .map(|reference| format!("{}@{reference}", package.display_name))
}

fn detect_source(
    root: &PackageRoot,
    manifest_name: &str,
    resolved: Option<&str>,
) -> GlobalPackageSource {
    if let Some(resolved) = resolved {
        if resolved.starts_with("file:") || resolved.starts_with("directory:") {
            return GlobalPackageSource::Local;
        }
        if is_registry_tarball_url(resolved) {
            if !manifest_name.is_empty() && manifest_name != root.install_key {
                return GlobalPackageSource::Alias;
            }
            return GlobalPackageSource::Registry;
        }
        if resolved.starts_with("http://") || resolved.starts_with("https://") {
            return GlobalPackageSource::Remote;
        }
    }
    if let Ok(metadata) = std::fs::symlink_metadata(&root.root) {
        if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(&root.root).unwrap_or_default();
            let target = target.to_string_lossy().replace('\\', "/");
            if target.contains(".pnpm/") || target.contains("/store/") {
                return GlobalPackageSource::Registry;
            }
            return GlobalPackageSource::Link;
        }
    }
    if !manifest_name.is_empty() && manifest_name != root.install_key {
        return GlobalPackageSource::Alias;
    }
    GlobalPackageSource::Unknown
}

/// The resolved source npm itself records in `.package-lock.json`, or the
/// symlink target for a linked install. This is the unforgeable identity npm
/// 12 matches allow entries against; the manifest name and the install key are
/// not.
fn resolved_source(context: &GlobalDiagnosticContext, root: &PackageRoot) -> Option<String> {
    if let GlobalPackageLayout::NpmPrefix { prefix } = &context.layout {
        let modules = prefix.join(if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        });
        if let Some(resolved) = npm_resolved(&modules, &root.install_key) {
            return Some(resolved);
        }
        if let Some(resolved) = sources::recorded_source(context, root) {
            return Some(resolved);
        }
    }
    let metadata = std::fs::symlink_metadata(&root.root).ok()?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(&root.root).ok()?;
        return Some(target.to_string_lossy().replace('\\', "/"));
    }
    None
}

/// npm 12's `isRegistryNode` check: an HTTP(S) tarball URL with a `/-/`
/// segment. A plain `https://example.com/pkg.tgz` is a remote tarball, not a
/// registry package, and `matchRegistry` refuses it.
fn is_registry_tarball_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    path.contains("/-/")
}

fn npm_resolved(modules: &Path, install_key: &str) -> Option<String> {
    let path = modules.join(".package-lock.json");
    let bytes = read_stable_regular_file(&path, MAX_MANIFEST_BYTES).ok()?;
    let lock: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let key = format!("node_modules/{install_key}");
    lock["packages"]
        .get(&key)
        .and_then(|entry| entry["resolved"].as_str())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Policy resolution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ConfigLayer {
    source: GlobalPolicySource,
    values: BTreeMap<String, String>,
}

fn resolve_policy(
    context: &GlobalDiagnosticContext,
    package: &GlobalPackageIdentity,
    osdk: Option<&OsdkInstallPolicy>,
) -> GlobalScriptPolicy {
    if let Some(osdk) = osdk {
        return policy_from_requested(&osdk.requested, package);
    }
    let config = config_layers(context);
    match context.manager.kind {
        GlobalManagerKind::Npm => resolve_npm_policy(context, package, &config),
        GlobalManagerKind::Pnpm => resolve_pnpm_policy(context, package, &config),
    }
}

/// Map an osdk-recorded build policy onto the same policy vocabulary used for
/// native installs, so the shim and doctor render one kind of message.
fn policy_from_requested(
    requested: &GlobalRequestedPolicy,
    package: &GlobalPackageIdentity,
) -> GlobalScriptPolicy {
    match requested {
        GlobalRequestedPolicy::Deny => GlobalScriptPolicy::Blocked {
            reason: GlobalBlockReason::IgnoreScripts,
            source: GlobalPolicySource::OsdkInstall,
        },
        GlobalRequestedPolicy::AllowAll => GlobalScriptPolicy::Allowed {
            source: GlobalPolicySource::OsdkInstall,
        },
        GlobalRequestedPolicy::Packages(entries) => {
            if allow_list_covers(entries, package) {
                GlobalScriptPolicy::Allowed {
                    source: GlobalPolicySource::OsdkInstall,
                }
            } else {
                GlobalScriptPolicy::Blocked {
                    reason: GlobalBlockReason::NotAllowListed,
                    source: GlobalPolicySource::OsdkInstall,
                }
            }
        }
        GlobalRequestedPolicy::Unknown(reason) => GlobalScriptPolicy::Unknown {
            reason: reason.clone(),
            locations: Vec::new(),
        },
    }
}

fn resolve_npm_policy(
    context: &GlobalDiagnosticContext,
    package: &GlobalPackageIdentity,
    config: &ConfigSet,
) -> GlobalScriptPolicy {
    let layers = &config.layers;
    let Some(major) = manager_major(context.manager.version.as_deref()) else {
        return GlobalScriptPolicy::Unknown {
            reason: format!(
                "the npm version of {} could not be read",
                context.manager.executable.display()
            ),
            locations: config_locations(config),
        };
    };
    if let Some((value, source)) = lookup_bool(layers, "ignore-scripts") {
        if value {
            return GlobalScriptPolicy::Blocked {
                reason: GlobalBlockReason::IgnoreScripts,
                source,
            };
        }
    }
    if let Some((true, source)) = lookup_bool(layers, "dangerously-allow-all-scripts") {
        return GlobalScriptPolicy::Allowed { source };
    }
    // npm < 12 runs install scripts by default and ignores `allow-scripts`.
    if major < 12 {
        return default_or_unknown(
            config,
            GlobalScriptPolicy::Allowed {
                source: GlobalPolicySource::Default,
            },
        );
    }
    let policy = match lookup_allow_scripts(layers) {
        Some((entries, source)) => {
            match npm_allow_scripts_coverage(&entries, package, &context.cwd) {
                AllowCoverage::Covered => GlobalScriptPolicy::Allowed { source },
                AllowCoverage::NotCovered => GlobalScriptPolicy::Blocked {
                    reason: GlobalBlockReason::NotAllowListed,
                    source,
                },
                // npm 12 fails closed when the resolved source cannot be verified,
                // so an entry that might match is not an actual allow.
                AllowCoverage::Unknown => GlobalScriptPolicy::Unknown {
                    reason: format!(
                        "the resolved source of {} could not be verified against allow-scripts",
                        package.display_name
                    ),
                    locations: config_locations(config),
                },
            }
        }
        None => GlobalScriptPolicy::Blocked {
            reason: GlobalBlockReason::NotAllowListed,
            source: GlobalPolicySource::Default,
        },
    };
    default_or_unknown(config, policy)
}

fn resolve_pnpm_policy(
    context: &GlobalDiagnosticContext,
    package: &GlobalPackageIdentity,
    config: &ConfigSet,
) -> GlobalScriptPolicy {
    let layers = &config.layers;
    let Some(major) = manager_major(context.manager.version.as_deref()) else {
        return GlobalScriptPolicy::Unknown {
            reason: format!(
                "the pnpm version of {} could not be read",
                context.manager.executable.display()
            ),
            locations: config_locations(config),
        };
    };
    let workspace = config.pnpm_workspace.as_ref();
    let workspace_bool = |key: &str, value: Option<bool>| {
        layers
            .iter()
            .find_map(|layer| {
                if matches!(layer.source, GlobalPolicySource::Cli) {
                    layer
                        .values
                        .get(key)
                        .map(|value| (parse_bool(value), layer.source.clone()))
                } else {
                    None
                }
            })
            .or_else(|| {
                workspace.and_then(|(path, _)| {
                    value.map(|value| (value, GlobalPolicySource::GlobalConfig(path.clone())))
                })
            })
            .or_else(|| lookup_bool(layers, key))
    };
    if let Some((value, source)) = workspace_bool(
        "ignore-scripts",
        workspace.and_then(|(_, policy)| policy.ignore_scripts),
    ) {
        if value {
            return GlobalScriptPolicy::Blocked {
                reason: GlobalBlockReason::IgnoreScripts,
                source,
            };
        }
    }
    if let Some((true, source)) = workspace_bool(
        "dangerously-allow-all-builds",
        workspace.and_then(|(_, policy)| policy.dangerously_allow_all_builds),
    ) {
        return GlobalScriptPolicy::Allowed { source };
    }
    if major == 11 {
        return resolve_pnpm_workspace_builds(package, config);
    }
    if let Some((entries, source)) = lookup_allow_builds(layers) {
        if allow_list_covers(&entries, package) {
            return GlobalScriptPolicy::Allowed { source };
        }
        return GlobalScriptPolicy::Blocked {
            reason: GlobalBlockReason::BuildsNotApproved,
            source,
        };
    }
    // pnpm 9 runs dependency build scripts by default; 10+ blocks unreviewed
    // builds until they are approved.
    if major < 10 {
        return default_or_unknown(
            config,
            GlobalScriptPolicy::Allowed {
                source: GlobalPolicySource::Default,
            },
        );
    }
    default_or_unknown(
        config,
        GlobalScriptPolicy::Blocked {
            reason: GlobalBlockReason::BuildsNotApproved,
            source: GlobalPolicySource::Default,
        },
    )
}

fn resolve_pnpm_workspace_builds(
    package: &GlobalPackageIdentity,
    config: &ConfigSet,
) -> GlobalScriptPolicy {
    let mut builds = config
        .pnpm_workspace
        .as_ref()
        .and_then(|(_, policy)| policy.allow_builds.clone())
        .unwrap_or_default();
    let cli = first_non_empty(
        &config.layers,
        &[LayerKind::Cli, LayerKind::Environment],
        "allow-build",
    );
    if let Some((entries, _)) = &cli {
        for entry in entries {
            let (name, allowed) = entry
                .strip_prefix('!')
                .map_or((entry.as_str(), true), |name| (name, false));
            builds.insert(name.to_string(), serde_yaml::Value::Bool(allowed));
        }
    }
    let source = config
        .pnpm_workspace
        .as_ref()
        .filter(|(_, policy)| policy.allow_builds.is_some())
        .map(|(path, _)| GlobalPolicySource::GlobalConfig(path.clone()))
        .unwrap_or(GlobalPolicySource::Default);
    let mut allowed = false;
    let mut unknown = false;
    let mut allowed_source = source.clone();
    let file_rule = pnpm_file_rule(package);
    for (entry, value) in &builds {
        let entry_source = cli
            .as_ref()
            .filter(|(entries, _)| {
                entries
                    .iter()
                    .any(|value| value.trim_start_matches('!') == entry)
            })
            .map(|(_, source)| source.clone())
            .unwrap_or_else(|| source.clone());
        let exact_file = file_rule.as_ref() == Some(entry);
        if exact_file || name_entry_matches(entry, package) {
            match value.as_bool() {
                // pnpm applies matching denials before matching permissions.
                Some(false) => {
                    return GlobalScriptPolicy::Blocked {
                        reason: GlobalBlockReason::BuildsNotApproved,
                        source: entry_source,
                    };
                }
                Some(true) if file_rule.is_some() && !exact_file => continue,
                Some(true) => {
                    allowed = true;
                    allowed_source = entry_source;
                }
                None => unknown = true,
            }
        } else if file_rule.is_some()
            && entry.starts_with(&format!("{}@file:", package.display_name))
        {
            continue;
        } else if split_package_spec(entry).0 == package.display_name
            && split_package_spec(entry)
                .1
                .as_deref()
                .is_some_and(|version| version != "*" && !version.split("||").all(is_exact_version))
        {
            // More complex pnpm dep-path/range rules need the manager's graph;
            // do not turn an unsupported identity into a permission.
            unknown = true;
        }
    }
    if unknown || !config.unreadable.is_empty() {
        return GlobalScriptPolicy::Unknown {
            reason: "the pnpm global workspace build rules could not be fully resolved".into(),
            locations: config_locations(config),
        };
    }
    if allowed {
        GlobalScriptPolicy::Allowed {
            source: allowed_source,
        }
    } else {
        GlobalScriptPolicy::Blocked {
            reason: GlobalBlockReason::BuildsNotApproved,
            source,
        }
    }
}

/// A conclusion that rests only on the manager default cannot be trusted while
/// a higher-priority config file exists but could not be read.
fn default_or_unknown(config: &ConfigSet, policy: GlobalScriptPolicy) -> GlobalScriptPolicy {
    let default = matches!(
        &policy,
        GlobalScriptPolicy::Allowed {
            source: GlobalPolicySource::Default,
        } | GlobalScriptPolicy::Blocked {
            source: GlobalPolicySource::Default,
            ..
        }
    );
    if default && !config.unreadable.is_empty() {
        return GlobalScriptPolicy::Unknown {
            reason: "one or more package-manager config files could not be read".into(),
            locations: config.unreadable.clone(),
        };
    }
    policy
}

fn manager_major(version: Option<&str>) -> Option<u64> {
    let version = version?;
    let head = version.trim().trim_start_matches('v');
    let major = head.split(['.', '-', '+']).next()?;
    major.parse().ok()
}

fn lookup_bool(layers: &[ConfigLayer], key: &str) -> Option<(bool, GlobalPolicySource)> {
    for layer in layers {
        if let Some(value) = layer.values.get(key) {
            return Some((parse_bool(value), layer.source.clone()));
        }
    }
    None
}

fn parse_bool(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        // npm treats an empty environment value for a boolean as `true`.
        return true;
    }
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

fn lookup_allow_scripts(layers: &[ConfigLayer]) -> Option<(Vec<String>, GlobalPolicySource)> {
    // CLI and environment form one group; the first non-empty one wins. The
    // `.npmrc` cascade (user, global, builtin) is the second group. Project
    // configuration is never read for a global install.
    if let Some(entry) = first_non_empty(
        layers,
        &[LayerKind::Cli, LayerKind::Environment],
        "allow-scripts",
    ) {
        return Some(entry);
    }
    for layer in layers {
        if matches!(
            layer.source,
            GlobalPolicySource::UserConfig(_)
                | GlobalPolicySource::GlobalConfig(_)
                | GlobalPolicySource::BuiltinConfig(_)
        ) {
            if let Some(value) = layer.values.get("allow-scripts") {
                let entries = split_allow_list(value);
                if !entries.is_empty() {
                    return Some((entries, layer.source.clone()));
                }
            }
        }
    }
    None
}

fn lookup_allow_builds(layers: &[ConfigLayer]) -> Option<(Vec<String>, GlobalPolicySource)> {
    if let Some(entry) = first_non_empty(
        layers,
        &[LayerKind::Cli, LayerKind::Environment],
        "allow-build",
    ) {
        return Some(entry);
    }
    for layer in layers {
        if matches!(
            layer.source,
            GlobalPolicySource::UserConfig(_)
                | GlobalPolicySource::GlobalConfig(_)
                | GlobalPolicySource::BuiltinConfig(_)
        ) {
            for key in [
                "allow-build",
                "only-built-dependencies",
                "onlyBuiltDependencies",
            ] {
                if let Some(value) = layer.values.get(key) {
                    let entries = split_allow_list(value);
                    if !entries.is_empty() {
                        return Some((entries, layer.source.clone()));
                    }
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerKind {
    Cli,
    Environment,
}

fn first_non_empty(
    layers: &[ConfigLayer],
    kinds: &[LayerKind],
    key: &str,
) -> Option<(Vec<String>, GlobalPolicySource)> {
    for kind in kinds {
        for layer in layers {
            let matches_kind = match kind {
                LayerKind::Cli => matches!(layer.source, GlobalPolicySource::Cli),
                LayerKind::Environment => {
                    matches!(layer.source, GlobalPolicySource::Environment)
                }
            };
            if !matches_kind {
                continue;
            }
            if let Some(value) = layer.values.get(key) {
                let entries = split_allow_list(value);
                if !entries.is_empty() {
                    return Some((entries, layer.source.clone()));
                }
            }
        }
    }
    None
}

fn split_allow_list(value: &str) -> Vec<String> {
    // npm 12's `parse-allow-scripts-list` splits only on commas. A newline is
    // not a separator, so splitting on it here would invent allow entries the
    // real manager never sees.
    value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowCoverage {
    Covered,
    NotCovered,
    /// The entry may match, but the package's resolved source cannot be
    /// verified, so npm 12 itself would fail closed. Report Unknown instead of
    /// claiming the scripts were allowed.
    Unknown,
}

fn allow_list_covers(entries: &[String], package: &GlobalPackageIdentity) -> bool {
    // osdk's own package lists and pnpm's `onlyBuiltDependencies` are
    // name-based. Source-aware matching is only for npm 12's native
    // `allow-scripts`, handled by `npm_allow_scripts_coverage`.
    entries
        .iter()
        .any(|entry| name_entry_matches(entry, package))
}

fn name_entry_matches(entry: &str, package: &GlobalPackageIdentity) -> bool {
    let entry = entry.trim();
    if entry.is_empty() {
        return false;
    }
    let (name, version) = split_package_spec(entry);
    if name != package.install_key && name != package.display_name {
        return false;
    }
    let Some(version) = version else {
        // Bare package name: npm 12 treats it as a name-only allow.
        return true;
    };
    version_entry_matches(&version, package.version.as_deref())
}

fn version_entry_matches(version: &str, installed: Option<&str>) -> bool {
    let version = version.trim();
    if version.is_empty() || version == "*" {
        // `pkg@` and `pkg@*` are also name-only allows.
        return true;
    }
    let Some(installed) = installed else {
        return false;
    };
    let parts: Vec<&str> = version.split("||").map(str::trim).collect();
    if parts.len() == 1 {
        // A single entry is npm's `version` type: the raw spec must equal the
        // installed version exactly. Ranges and tags are rejected by npm.
        return is_exact_version(parts[0]) && parts[0] == installed;
    }
    // npm 12 also accepts exact versions joined by `||`. Every part must be a
    // plain version (no `^`, `~`, `>=`, tags, or per-part package names), and
    // semver comparison ignores `v` prefixes and build metadata.
    if !parts.iter().all(|part| is_exact_version(part)) {
        return false;
    }
    let installed = normalize_version(installed);
    parts
        .iter()
        .any(|part| normalize_version(part) == installed)
}

/// npm 12 matches `allow-scripts` entries against the resolved source, not the
/// manifest name. `matchRegistry` refuses file/remote nodes; `matchFileOrDir`
/// matches only file/directory sources; alias policy keys never match.
fn npm_allow_scripts_coverage(
    entries: &[String],
    package: &GlobalPackageIdentity,
    cwd: &Path,
) -> AllowCoverage {
    if package.source == GlobalPackageSource::Unknown || package.resolved_identity.is_none() {
        return AllowCoverage::Unknown;
    }
    let mut unknown = false;
    for entry in entries {
        match allow_entry_coverage(entry, package, cwd) {
            AllowCoverage::Covered => return AllowCoverage::Covered,
            AllowCoverage::Unknown => unknown = true,
            AllowCoverage::NotCovered => {}
        }
    }
    if unknown {
        AllowCoverage::Unknown
    } else {
        AllowCoverage::NotCovered
    }
}

fn allow_entry_coverage(entry: &str, package: &GlobalPackageIdentity, cwd: &Path) -> AllowCoverage {
    let entry = entry.trim();
    if entry.is_empty() {
        return AllowCoverage::NotCovered;
    }
    if let Some(path) = entry
        .strip_prefix("file:")
        .or_else(|| entry.strip_prefix("directory:"))
    {
        return match_source_path(path, package, cwd);
    }
    if entry.starts_with("http://") || entry.starts_with("https://") {
        return match_source_url(entry, package);
    }
    if entry.starts_with("npm:") {
        // npm's `matches` dispatcher returns false for alias policy keys; the
        // real package name must be used.
        return AllowCoverage::NotCovered;
    }
    if entry.starts_with("git+")
        || entry.starts_with("git://")
        || entry.starts_with("github:")
        || entry.starts_with("gitlab:")
        || entry.starts_with("bitbucket:")
    {
        return AllowCoverage::NotCovered;
    }
    if looks_like_path(entry) {
        return match_source_path(entry, package, cwd);
    }
    match_registry_entry(entry, package)
}

fn looks_like_path(entry: &str) -> bool {
    entry.starts_with('/')
        || entry.starts_with("./")
        || entry.starts_with("../")
        || entry.starts_with("\\\\")
        || (entry.len() >= 3
            && entry.as_bytes()[0].is_ascii_alphabetic()
            && entry.as_bytes()[1] == b':'
            && matches!(entry.as_bytes()[2], b'/' | b'\\'))
}

fn match_source_path(entry: &str, package: &GlobalPackageIdentity, cwd: &Path) -> AllowCoverage {
    if !matches!(
        package.source,
        GlobalPackageSource::Local | GlobalPackageSource::Link
    ) {
        return AllowCoverage::NotCovered;
    }
    let Some(resolved) = package.resolved_identity.as_deref() else {
        return AllowCoverage::Unknown;
    };
    let resolved = resolved
        .strip_prefix("file:")
        .or_else(|| resolved.strip_prefix("directory:"))
        .unwrap_or(resolved);
    // A link target is relative to the link's own directory; a lockfile
    // `file:` value is relative to the command's working directory.
    let base = if package.source == GlobalPackageSource::Link {
        package.root.parent().unwrap_or(cwd)
    } else {
        cwd
    };
    let entry = absolute_path(cwd, entry);
    let resolved = absolute_path(base, resolved);
    if normalize_path(&entry) == normalize_path(&resolved) {
        AllowCoverage::Covered
    } else {
        AllowCoverage::NotCovered
    }
}

fn absolute_path(base: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value.replace('\\', "/"));
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn normalize_path(path: &Path) -> String {
    let mut normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if cfg!(windows) {
        normalized = normalized.to_ascii_lowercase();
    }
    normalized
}

fn match_source_url(entry: &str, package: &GlobalPackageIdentity) -> AllowCoverage {
    if package.source != GlobalPackageSource::Remote {
        return AllowCoverage::NotCovered;
    }
    let Some(resolved) = package.resolved_identity.as_deref() else {
        return AllowCoverage::Unknown;
    };
    if entry == resolved {
        AllowCoverage::Covered
    } else {
        AllowCoverage::NotCovered
    }
}

fn match_registry_entry(entry: &str, package: &GlobalPackageIdentity) -> AllowCoverage {
    let (name, version) = split_package_spec(entry);
    match package.source {
        GlobalPackageSource::Registry | GlobalPackageSource::Alias => {}
        // Without a resolved source there is no trusted identity to match. An
        // entry aimed at this package could not be verified, so report Unknown
        // instead of guessing from the attacker-controlled manifest name.
        GlobalPackageSource::Unknown
            if name == package.install_key || name == package.display_name =>
        {
            return AllowCoverage::Unknown;
        }
        _ => return AllowCoverage::NotCovered,
    }
    let Some(resolved) = package.resolved_identity.as_deref() else {
        return AllowCoverage::Unknown;
    };
    let Some((trusted_name, trusted_version)) = registry_identity_from_url(resolved) else {
        return AllowCoverage::Unknown;
    };
    if name != trusted_name {
        return AllowCoverage::NotCovered;
    }
    match version {
        None => AllowCoverage::Covered,
        Some(version) => {
            if version.trim().is_empty() || version.trim() == "*" {
                return AllowCoverage::Covered;
            }
            if trusted_version.is_none() {
                return AllowCoverage::Unknown;
            }
            if version_entry_matches(&version, trusted_version.as_deref()) {
                AllowCoverage::Covered
            } else {
                AllowCoverage::NotCovered
            }
        }
    }
}

/// Extract the trusted registry identity from a tarball URL, for example
/// `https://registry.npmjs.org/@scope/pkg/-/pkg-1.2.3.tgz` -> `("@scope/pkg",
/// "1.2.3")`. The unpacked manifest is attacker-controlled, so it is never
/// used here.
fn registry_identity_from_url(url: &str) -> Option<(String, Option<String>)> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let dash = segments.iter().position(|segment| *segment == "-")?;
    let name = if dash >= 2 && segments[dash - 2].starts_with('@') {
        format!("{}/{}", segments[dash - 2], segments[dash - 1])
    } else if dash >= 1 {
        segments[dash - 1].to_string()
    } else {
        return None;
    };
    let file = segments.last()?;
    let stem = file.strip_suffix(".tgz").unwrap_or(file);
    let last = name.rsplit('/').next().unwrap_or(name.as_str());
    let version = stem
        .strip_prefix(last)
        .and_then(|rest| rest.strip_prefix('-'))
        .map(str::to_string);
    Some((name, version))
}

/// True when `spec` is a single exact semver version (optionally `v`-prefixed
/// and with build metadata), not a range, tag, or partial version.
fn is_exact_version(spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return false;
    }
    let core = spec.strip_prefix('v').unwrap_or(spec);
    let core = core.split('+').next().unwrap_or(core);
    let (numbers, prerelease) = match core.split_once('-') {
        Some((numbers, prerelease)) => (numbers, Some(prerelease)),
        None => (core, None),
    };
    let segments: Vec<&str> = numbers.split('.').collect();
    if segments.len() != 3
        || !segments
            .iter()
            .all(|segment| !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    match prerelease {
        Some(prerelease) => {
            !prerelease.is_empty()
                && prerelease
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        }
        None => true,
    }
}

/// Drop a leading `v` and build metadata so semver-equivalent spellings
/// compare equal, matching `semver.satisfies` in npm 12.
fn normalize_version(version: &str) -> &str {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    version.split('+').next().unwrap_or(version)
}

/// Split `name@version`, keeping a leading scope (`@scope/name`) intact.
fn split_package_spec(spec: &str) -> (String, Option<String>) {
    if let Some(rest) = spec.strip_prefix('@') {
        match rest.split_once('@') {
            Some((name, version)) => (format!("@{name}"), Some(version.to_string())),
            None => (spec.to_string(), None),
        }
    } else {
        match spec.split_once('@') {
            Some((name, version)) => (name.to_string(), Some(version.to_string())),
            None => (spec.to_string(), None),
        }
    }
}

fn config_locations(config: &ConfigSet) -> Vec<PathBuf> {
    let mut locations: Vec<PathBuf> = config
        .layers
        .iter()
        .filter_map(|layer| match &layer.source {
            GlobalPolicySource::UserConfig(path)
            | GlobalPolicySource::GlobalConfig(path)
            | GlobalPolicySource::BuiltinConfig(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    locations.extend(config.unreadable.iter().cloned());
    locations.extend(config.pnpm_workspace.iter().map(|(path, _)| path.clone()));
    locations.sort();
    locations.dedup();
    locations
}

#[derive(Debug, Default)]
struct ConfigSet {
    layers: Vec<ConfigLayer>,
    pnpm_workspace: Option<(PathBuf, PnpmWorkspacePolicy)>,
    /// Files that exist but could not be read. A default-based conclusion is
    /// downgraded to `Unknown` while any of these remain, because the file may
    /// carry a higher-priority value.
    unreadable: Vec<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PnpmWorkspacePolicy {
    allow_builds: Option<BTreeMap<String, serde_yaml::Value>>,
    ignore_scripts: Option<bool>,
    dangerously_allow_all_builds: Option<bool>,
}

fn config_layers(context: &GlobalDiagnosticContext) -> ConfigSet {
    let mut set = ConfigSet::default();
    let cli = parse_cli_values(&context.invocation.config_args, context.manager.kind);
    if !cli.is_empty() {
        set.layers.push(ConfigLayer {
            source: GlobalPolicySource::Cli,
            values: cli,
        });
    }
    let env = environment_values(&context.child_env);
    if !env.is_empty() {
        set.layers.push(ConfigLayer {
            source: GlobalPolicySource::Environment,
            values: env,
        });
    }
    for (source, path) in config_files(context) {
        match read_config_file(&path, &context.child_env) {
            Ok(values) => set.layers.push(ConfigLayer { source, values }),
            Err(ConfigReadError::Missing) => {}
            Err(ConfigReadError::Unreadable) => set.unreadable.push(path),
        }
    }
    // pnpm 11 loads dependency build settings from its own global workspace,
    // not the invoking project's workspace or XDG config.yaml.
    if context.manager.kind == GlobalManagerKind::Pnpm
        && manager_major(context.manager.version.as_deref()) == Some(11)
    {
        let home = context.layout.root();
        let global_dir = set
            .layers
            .iter()
            .find_map(|layer| layer.values.get("global-dir"))
            .map(|value| resolve_config_path(context, value))
            .unwrap_or_else(|| match &context.layout {
                GlobalPackageLayout::PnpmGlobalDir { directory } => directory.clone(),
                _ => home.join("global"),
            });
        let path = global_dir.join("v11/pnpm-workspace.yaml");
        match read_pnpm_workspace(&path) {
            Ok(policy) => set.pnpm_workspace = Some((path, policy)),
            Err(ConfigReadError::Missing) => {}
            Err(ConfigReadError::Unreadable) => set.unreadable.push(path),
        }
    }
    set
}

fn read_pnpm_workspace(path: &Path) -> Result<PnpmWorkspacePolicy, ConfigReadError> {
    let bytes = match read_stable_regular_file(path, MAX_CONFIG_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfigReadError::Missing)
        }
        Err(_) => return Err(ConfigReadError::Unreadable),
    };
    serde_yaml::from_slice(&bytes).map_err(|_| ConfigReadError::Unreadable)
}

enum ConfigReadError {
    Missing,
    Unreadable,
}

fn read_config_file(
    path: &Path,
    env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ConfigReadError> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfigReadError::Missing)
        }
        Err(_) => return Err(ConfigReadError::Unreadable),
    };
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(ConfigReadError::Unreadable);
    }
    let text = std::fs::read_to_string(path).map_err(|_| ConfigReadError::Unreadable)?;
    parse_npmrc(&text, env).ok_or(ConfigReadError::Unreadable)
}

/// Parse an npmrc file, expanding `${VAR}` placeholders from the child
/// environment the way npm does. An unresolved required placeholder leaves
/// the effective path uncertain, so diagnosis reports the file unreadable.
fn parse_npmrc(text: &str, env: &BTreeMap<String, String>) -> Option<BTreeMap<String, String>> {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = expand_env(&unquote(value.trim()), env)?;
        if let Some(base) = key.strip_suffix("[]") {
            // npm/pnpm accept repeated `key[]=value` entries.
            let entry = values.entry(base.to_string()).or_default();
            if !entry.is_empty() {
                entry.push(',');
            }
            entry.push_str(&value);
        } else {
            values.insert(key.to_string(), value);
        }
    }
    Some(values)
}

/// Expand npm's environment syntax, including optional and escaped variables.
/// An unresolved required variable is conservative Unknown for diagnosis.
fn expand_env(value: &str, env: &BTreeMap<String, String>) -> Option<String> {
    // Keep the regex engine out of the shim. A second '$' terminates a
    // malformed candidate, so nested starts are still visited in linear time.
    let mut result = String::with_capacity(value.len());
    let mut end = 0;
    for (start, _) in value.match_indices("${") {
        let tail = &value[start + 2..];
        let Some(boundary) = tail.find(['$', '{', '}', '?']) else {
            break;
        };
        let (name, rest) = tail.split_at(boundary);
        let optional = rest.starts_with("?}");
        if name.is_empty() || !(optional || rest.starts_with('}')) {
            continue;
        }

        // Each pair of backslashes contributes one literal slash. An odd
        // one escapes the entire placeholder, including an optional '?'.
        let prefix = &value[end..start];
        let escapes = prefix.len() - prefix.trim_end_matches('\\').len();
        result.push_str(&prefix[..prefix.len() - escapes.div_ceil(2)]);
        end = start + 2 + name.len() + if optional { 2 } else { 1 };
        if escapes % 2 == 1 {
            result.push_str(&value[start..end]);
            continue;
        }

        let replacement = if cfg!(windows) {
            env_value(env, name)
        } else {
            env.get(name).cloned()
        };
        match replacement {
            Some(value) => result.push_str(&value),
            None if optional => {}
            None => return None,
        }
    }
    result.push_str(&value[end..]);
    Some(result)
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\'')
        {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

fn config_files(context: &GlobalDiagnosticContext) -> Vec<(GlobalPolicySource, PathBuf)> {
    let mut files = Vec::new();
    let cli = parse_cli_values(&context.invocation.config_args, context.manager.kind);
    let env = |key: &str| env_value(&context.child_env, key);
    // npm loads builtin defaults before selecting the user/global files.
    let builtin_config =
        manager_package_root(&context.manager.executable, context.manager.kind.label())
            .map(|root| root.join("npmrc"));
    let builtin_values = builtin_config
        .as_deref()
        .and_then(|path| read_config_file(path, &context.child_env).ok());

    let home = env("HOME")
        .or_else(|| env("USERPROFILE"))
        .map(PathBuf::from);
    let prefix_override = cli
        .get("prefix")
        .cloned()
        .or_else(|| env("npm_config_prefix"))
        .or_else(|| env("pnpm_config_prefix"));

    let user_config = cli
        .get("userconfig")
        .cloned()
        .or_else(|| env("npm_config_userconfig"))
        .or_else(|| {
            builtin_values
                .as_ref()
                .and_then(|values| values.get("userconfig"))
                .cloned()
        })
        .map(|value| resolve_config_path(context, &value))
        .or_else(|| home.map(|home| home.join(".npmrc")));
    // npm lets the user npmrc redirect `prefix` and `globalconfig`. Read it
    // first so the global layer points at the file npm would actually use.
    let user_values = user_config
        .as_deref()
        .and_then(|path| read_config_file(path, &context.child_env).ok());
    if let Some(path) = user_config {
        files.push((GlobalPolicySource::UserConfig(path.clone()), path));
    }

    let prefix = prefix_override
        .map(|value| resolve_config_path(context, &value))
        .or_else(|| {
            user_values
                .as_ref()
                .and_then(|values| values.get("prefix"))
                .map(|value| resolve_config_path(context, value))
        })
        .or_else(|| {
            builtin_values
                .as_ref()
                .and_then(|values| values.get("prefix"))
                .map(|value| resolve_config_path(context, value))
        })
        .unwrap_or_else(|| context.layout.root().to_path_buf());
    let global_config = cli
        .get("globalconfig")
        .cloned()
        .or_else(|| env("npm_config_globalconfig"))
        .or_else(|| {
            user_values
                .as_ref()
                .and_then(|values| values.get("globalconfig"))
                .cloned()
        })
        .or_else(|| {
            builtin_values
                .as_ref()
                .and_then(|values| values.get("globalconfig"))
                .cloned()
        })
        .map(|value| resolve_config_path(context, &value))
        .or_else(|| Some(prefix.join("etc").join("npmrc")));
    if let Some(path) = global_config {
        files.push((GlobalPolicySource::GlobalConfig(path.clone()), path));
    }

    if let Some(path) = builtin_config {
        files.push((GlobalPolicySource::BuiltinConfig(path.clone()), path));
    }

    files
}

fn resolve_config_path(context: &GlobalDiagnosticContext, value: &str) -> PathBuf {
    if value.starts_with("~/") || cfg!(windows) && value.starts_with("~\\") {
        if let Some(home) = env_value(&context.child_env, "HOME")
            .or_else(|| env_value(&context.child_env, "USERPROFILE"))
        {
            return PathBuf::from(home).join(&value[2..]);
        }
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        context.cwd.join(path)
    }
}

fn environment_values(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for (key, value) in env {
        let lower = key.to_ascii_lowercase();
        let Some(rest) = lower
            .strip_prefix("npm_config_")
            .or_else(|| lower.strip_prefix("pnpm_config_"))
        else {
            continue;
        };
        let config_key = rest.replace('_', "-");
        values.insert(config_key, value.clone());
    }
    values
}

fn env_value(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    if let Some(value) = env.get(key) {
        return Some(value.clone());
    }
    // npm/pnpm treat their config environment variables case-insensitively.
    let wanted = key.to_ascii_lowercase();
    env.iter()
        .find(|(name, _)| name.to_ascii_lowercase() == wanted)
        .map(|(_, value)| value.clone())
}

// ---------------------------------------------------------------------------
// CLI parsing / invocation classification
// ---------------------------------------------------------------------------

/// Whether the manager takes the next argv entry as this option's value.
///
/// The table lives in `package_registry::option_takes_separate_value`, which
/// the registry precheck also uses, so `--cache /path` and `--store-dir /path`
/// are skipped identically on both sides and cannot drift when an option is
/// added.
fn option_takes_value(kind: GlobalManagerKind, argument: &str) -> bool {
    let manager = match kind {
        GlobalManagerKind::Npm => PackageManager::Npm,
        GlobalManagerKind::Pnpm => PackageManager::Pnpm,
    };
    crate::package_registry::option_takes_separate_value(manager, kind.label(), None, argument)
}

fn parse_cli_values(args: &[String], kind: GlobalManagerKind) -> BTreeMap<String, String> {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            if let Some((key, value)) = rest.split_once('=') {
                push_cli_value(&mut values, key, value);
            } else if let Some(key) = rest.strip_prefix("no-") {
                values.insert(key.to_string(), "false".into());
            } else if option_takes_value(kind, arg) {
                if let Some(value) = args.get(index + 1) {
                    push_cli_value(&mut values, rest, value);
                    index += 1;
                }
            } else {
                values.insert(rest.to_string(), "true".into());
            }
        } else if let Some(rest) = arg.strip_prefix('-') {
            if rest == "g" {
                values.insert("global".into(), "true".into());
            }
        }
        index += 1;
    }
    values
}

fn push_cli_value(values: &mut BTreeMap<String, String>, key: &str, value: &str) {
    if key == "allow-build" || key == "allow-scripts" {
        let entry = values.entry(key.to_string()).or_default();
        if !entry.is_empty() {
            entry.push(',');
        }
        entry.push_str(value);
    } else {
        values.insert(key.to_string(), value.to_string());
    }
}

fn global_from_options(
    cli: &BTreeMap<String, String>,
    env: &BTreeMap<String, String>,
) -> Option<bool> {
    cli.get("global")
        .map(|value| parse_bool(value))
        .or_else(|| {
            cli.get("location")
                .map(|value| value.eq_ignore_ascii_case("global"))
        })
        .or_else(|| env_value(env, "npm_config_global").map(|value| parse_bool(&value)))
        .or_else(|| env_value(env, "pnpm_config_global").map(|value| parse_bool(&value)))
}

fn classify_invocation(
    kind: GlobalManagerKind,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> GlobalInvocation {
    let cli = parse_cli_values(args, kind);
    let (command, targets) = command_and_targets(args, kind);
    let command = command.unwrap_or_default().to_ascii_lowercase();
    let invocation_kind = match command.as_str() {
        "install" | "i" | "add" | "link" => GlobalInvocationKind::Install,
        "update" | "up" | "upgrade" | "rebuild" => GlobalInvocationKind::Update,
        "remove" | "uninstall" | "rm" | "un" => GlobalInvocationKind::Remove,
        _ => GlobalInvocationKind::Other,
    };
    let cli_bool = |key: &str| cli.get(key).map(|value| parse_bool(value));
    let env_bool = |key: &str| env_value(env, key).map(|value| parse_bool(&value));
    // CLI beats environment, and an explicit `--global=false`/`--no-global`
    // must not be read as "the key is present, so global".
    let global = global_from_options(&cli, env).unwrap_or(false);
    let dry_run = cli_bool("dry-run")
        .or_else(|| env_bool("npm_config_dry_run"))
        .or_else(|| env_bool("pnpm_config_dry_run"))
        .unwrap_or(false);
    GlobalInvocation {
        kind: invocation_kind,
        global,
        packages: targets,
        dry_run,
        config_args: args.to_vec(),
    }
}

fn command_and_targets(args: &[String], kind: GlobalManagerKind) -> (Option<String>, Vec<String>) {
    let manager = match kind {
        GlobalManagerKind::Npm => PackageManager::Npm,
        GlobalManagerKind::Pnpm => PackageManager::Pnpm,
    };
    let command_index =
        crate::package_registry::first_positional_index(manager, kind.label(), None, args, 0);
    let command = command_index.map(|index| args[index].clone());
    let mut targets = Vec::new();
    if let Some(command_index) = command_index {
        let mut start = command_index + 1;
        while let Some(index) = crate::package_registry::first_positional_index(
            manager,
            kind.label(),
            command.as_deref(),
            args,
            start,
        ) {
            targets.push(args[index].clone());
            start = index + 1;
        }
    }
    (command, targets)
}

// ---------------------------------------------------------------------------
// Manager metadata
// ---------------------------------------------------------------------------

/// Find the manager's own `package.json` by walking up from its executable.
///
/// Node installs `npm` as `<node>/bin/npm` (a symlink into
/// `<node>/lib/node_modules/npm`) and on Windows as `<node>/npm.cmd` with the
/// package under `<node>/node_modules/npm`. Both layouts are covered.
pub fn manager_version_from_executable(
    executable: &Path,
    kind: GlobalManagerKind,
) -> Option<String> {
    named_manager_version(executable, kind.label())
}

/// Identify Yarn from its installed package metadata without running a probe.
pub fn shared_yarn_version(executable: &Path) -> Option<String> {
    named_manager_version(executable, "yarn")
}

fn named_manager_version(executable: &Path, expected: &str) -> Option<String> {
    let root = manager_package_root(executable, expected)?;
    let bytes = read_stable_regular_file(&root.join("package.json"), MAX_MANIFEST_BYTES).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value["version"].as_str().map(str::to_string)
}

fn manager_package_root(executable: &Path, expected: &str) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    let mut current = dunce::simplified(&canonical).parent();
    let mut depth = 0;
    while let Some(dir) = current {
        if depth > 8 {
            break;
        }
        if package_name_matches(&dir.join("package.json"), expected) {
            return Some(dir.to_path_buf());
        }
        // Windows layout: `<node>/npm.cmd` with `<node>/node_modules/npm`.
        let sibling = dir.join("node_modules").join(expected);
        if package_name_matches(&sibling.join("package.json"), expected) {
            return Some(sibling);
        }
        // Unix layout: `<node>/bin/npm` with `<node>/lib/node_modules/npm`.
        // A symlinked `bin/npm` resolves inside the package itself, but a
        // copied or wrapped launcher needs this lookup.
        let sibling = dir.join("lib").join("node_modules").join(expected);
        if package_name_matches(&sibling.join("package.json"), expected) {
            return Some(sibling);
        }
        current = dir.parent();
        depth += 1;
    }
    None
}

fn package_name_matches(manifest: &Path, expected: &str) -> bool {
    let Ok(bytes) = read_stable_regular_file(manifest, MAX_MANIFEST_BYTES) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value["name"].as_str() == Some(expected)
}

// ---------------------------------------------------------------------------
// Remedies
// ---------------------------------------------------------------------------

fn remedies(
    context: &GlobalDiagnosticContext,
    package: &GlobalPackageIdentity,
    policy: &GlobalScriptPolicy,
    artifacts: &[GlobalBinObservation],
    osdk: Option<&OsdkInstallPolicy>,
) -> Vec<GlobalRemedy> {
    if let Some(osdk) = osdk {
        return osdk_remedies(context, package, policy, artifacts, osdk);
    }
    let mut remedies = Vec::new();
    match policy {
        GlobalScriptPolicy::Blocked { reason, source } => {
            if matches!(reason, GlobalBlockReason::IgnoreScripts) {
                remedies.push(GlobalRemedy::Inspect {
                    locations: config_locations_for(source),
                    reason: "ignore-scripts overrides every allow entry".into(),
                });
            } else {
                // Only a confirmed registry identity may be named as the
                // reinstall target. For a link, alias, local or remote tarball, or
                // unknown source the user must reuse the original command.
                let entry = if context.manager.kind == GlobalManagerKind::Npm {
                    npm_allow_entry(package)
                } else {
                    Some(pnpm_file_rule(package).unwrap_or_else(|| package.install_key.clone()))
                };
                if let Some(entry) = entry {
                    let reinstall = match package.source {
                        GlobalPackageSource::Registry
                            if context.manager.kind == GlobalManagerKind::Npm =>
                        {
                            package
                                .resolved_identity
                                .as_deref()
                                .and_then(registry_identity_from_url)
                                .and_then(|(name, version)| {
                                    version.map(|version| format!("{name}@{version}"))
                                })
                        }
                        GlobalPackageSource::Registry => Some(package.spec()),
                        _ => None,
                    };
                    remedies.push(GlobalRemedy::NativePolicy {
                        manager: context.manager.kind,
                        location: source.clone(),
                        entries: vec![entry],
                        reinstall,
                    });
                } else {
                    remedies.push(GlobalRemedy::NpmAllowUnverifiedSource);
                    remedies.push(GlobalRemedy::Inspect {
                        locations: vec![package.root.clone(), context.layout.root().to_path_buf()],
                        reason:
                            "the resolved source could not be verified for an allow-scripts entry"
                                .into(),
                    });
                }
            }
        }
        GlobalScriptPolicy::Unknown { locations, .. } => {
            if context.manager.kind == GlobalManagerKind::Npm
                && package.source == GlobalPackageSource::Unknown
            {
                remedies.push(GlobalRemedy::NpmAllowUnverifiedSource);
            }
            remedies.push(GlobalRemedy::Inspect {
                locations: locations.clone(),
                reason: "the effective script policy could not be determined".into(),
            });
        }
        GlobalScriptPolicy::Allowed { .. } => {}
    }
    if artifacts.iter().any(artifact_anomaly) {
        match package.source {
            GlobalPackageSource::Registry => remedies.push(GlobalRemedy::NativeReinstall {
                manager: context.manager.kind,
                spec: package.spec(),
            }),
            GlobalPackageSource::Local
            | GlobalPackageSource::Remote
            | GlobalPackageSource::Link
            | GlobalPackageSource::Alias
            | GlobalPackageSource::Unknown => {
                remedies.push(GlobalRemedy::ReinstallOriginalSource {
                    package: package.install_key.clone(),
                })
            }
        }
    }
    remedies
}

/// Use the same resolved identity as npm's policy matcher in repair hints.
fn npm_allow_entry(package: &GlobalPackageIdentity) -> Option<String> {
    let resolved = package.resolved_identity.as_deref()?;
    match package.source {
        GlobalPackageSource::Registry | GlobalPackageSource::Alias => {
            registry_identity_from_url(resolved).map(|(name, _)| name)
        }
        GlobalPackageSource::Local | GlobalPackageSource::Remote => Some(resolved.to_string()),
        GlobalPackageSource::Link => Some(format!("file:{resolved}")),
        GlobalPackageSource::Unknown => None,
    }
}

/// osdk-owned installs are not fixed by editing the user's native config: they
/// ran with empty isolated npmrc files. The only actionable step is to reinstall
/// through osdk with build scripts explicitly allowed.
fn osdk_remedies(
    context: &GlobalDiagnosticContext,
    package: &GlobalPackageIdentity,
    policy: &GlobalScriptPolicy,
    artifacts: &[GlobalBinObservation],
    osdk: &OsdkInstallPolicy,
) -> Vec<GlobalRemedy> {
    if let GlobalScriptPolicy::Unknown { reason, .. } = policy {
        return vec![GlobalRemedy::Inspect {
            locations: vec![context.layout.root().to_path_buf()],
            reason: reason.clone(),
        }];
    }
    if !(policy.is_blocked() || artifacts.iter().any(artifact_anomaly)) {
        return Vec::new();
    }
    // A local tarball, link, or alias is not a registry identity. Suggesting
    // `osdk use -g npm:<name>` would silently replace it with a different
    // package, so point at the original source instead of inventing a spec.
    if matches!(
        package.source,
        GlobalPackageSource::Local
            | GlobalPackageSource::Remote
            | GlobalPackageSource::Link
            | GlobalPackageSource::Alias
    ) {
        return vec![GlobalRemedy::Inspect {
            locations: vec![context.layout.root().to_path_buf()],
            reason: format!(
                "reinstall {} through osdk with the same original source; osdk cannot reconstruct it from the install receipt",
                package.display_name
            ),
        }];
    }
    // A package allow-list that omitted this package is widened by adding it,
    // not by switching the whole install to allow-all.
    let options = match (&osdk.requested, policy.is_blocked()) {
        (GlobalRequestedPolicy::Packages(entries), true) => {
            let mut entries = entries.clone();
            if !entries
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&package.install_key))
            {
                entries.push(package.install_key.clone());
            }
            BTreeMap::from([("allow_builds".to_string(), entries.join(","))])
        }
        // The policy already covers this package; only the artifact is broken.
        // Reinstall with the same per-package grant instead of widening it to
        // allow-all, which would expand the user's existing authorization.
        (GlobalRequestedPolicy::Packages(entries), false) => {
            BTreeMap::from([("allow_builds".to_string(), entries.join(","))])
        }
        _ => BTreeMap::from([("allow_builds".to_string(), "true".to_string())]),
    };
    vec![GlobalRemedy::OsdkReinstall {
        tool: osdk.tool.clone(),
        options,
    }]
}

fn config_locations_for(source: &GlobalPolicySource) -> Vec<PathBuf> {
    match source {
        GlobalPolicySource::UserConfig(path)
        | GlobalPolicySource::GlobalConfig(path)
        | GlobalPolicySource::BuiltinConfig(path) => vec![path.clone()],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Stable fingerprint / dedup state
// ---------------------------------------------------------------------------

fn fingerprint(context: &GlobalDiagnosticContext, diagnostic: &GlobalPackageDiagnostic) -> String {
    let mut hasher = Sha256::new();
    hasher.update(context.manager.kind.label().as_bytes());
    hasher.update([0]);
    hasher.update(context.manager.version.as_deref().unwrap_or("?").as_bytes());
    hasher.update([0]);
    hasher.update(diagnostic.package.install_key.as_bytes());
    hasher.update([0]);
    hasher.update(
        diagnostic
            .package
            .version
            .as_deref()
            .unwrap_or("?")
            .as_bytes(),
    );
    hasher.update([0]);
    for script in &diagnostic.scripts {
        hasher.update(script.label().as_bytes());
        hasher.update([0]);
    }
    hasher.update(diagnostic.policy.fingerprint().as_bytes());
    hasher.update([0]);
    for artifact in &diagnostic.artifacts {
        hasher.update(artifact.observation_key.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

fn bin_fingerprint(command: &str, path: &Path, state: GlobalBinState) -> String {
    let mut hasher = Sha256::new();
    hasher.update(command.as_bytes());
    hasher.update([0]);
    hasher.update(state_label(state).as_bytes());
    hasher.update([0]);
    let bytes = read_bin_sample(path);
    match bytes {
        Some(bytes) => hasher.update(&bytes),
        None => hasher.update(b"unreadable"),
    }
    hex::encode(hasher.finalize())
}

fn state_label(state: GlobalBinState) -> &'static str {
    match state {
        GlobalBinState::Present => "present",
        GlobalBinState::Missing => "missing",
        GlobalBinState::ExeShellText => "exe-shell-text",
        GlobalBinState::Unreadable => "unreadable",
        GlobalBinState::Unknown => "unknown",
    }
}

fn read_bin_sample(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = Vec::new();
    file.by_ref()
        .take(MAX_BIN_HASH_BYTES)
        .read_to_end(&mut buffer)
        .ok()?;
    Some(buffer)
}

/// On-disk record of the last diagnosis emitted for each package. Only stable
/// fingerprints are stored; no argv, environment, config text, or tokens.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct GlobalDiagnosticState {
    #[serde(default)]
    pub packages: BTreeMap<String, String>,
}

pub fn diagnostic_state_path(dirs: &Dirs) -> PathBuf {
    dirs.global_packages().join(".script-diagnostics.toml")
}

pub fn load_diagnostic_state(dirs: &Dirs) -> GlobalDiagnosticState {
    std::fs::read_to_string(diagnostic_state_path(dirs))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_diagnostic_state(
    dirs: &Dirs,
    state: &GlobalDiagnosticState,
) -> crate::error::Result<()> {
    let path = diagnostic_state_path(dirs);
    if let Some(parent) = path.parent() {
        crate::dirs::create_dir_all(parent)?;
    }
    let text = toml::to_string_pretty(state).map_err(|error| {
        crate::error::Error::config(format!("cannot serialize script diagnostics: {error}"))
    })?;
    std::fs::write(&path, text).map_err(|error| crate::error::Error::io(&path, error))
}

fn state_key(context: &GlobalDiagnosticContext, package: &GlobalPackageIdentity) -> String {
    format!(
        "{}|{}|{}",
        context.manager.kind.label(),
        context.layout.root().display(),
        package.install_key
    )
}

/// Record the current diagnosis and return only the packages whose actionable
/// observations changed since the last run.
///
/// `full_scan` clears entries for packages that disappeared (for example after
/// an uninstall). A healthy package also clears its entry, so a later
/// regression is reported again.
pub fn record_diagnostics(
    dirs: &Dirs,
    context: &GlobalDiagnosticContext,
    report: &GlobalDiagnosticReport,
    full_scan: bool,
) -> Vec<GlobalPackageDiagnostic> {
    let mut state = load_diagnostic_state(dirs);
    let mut changed = Vec::new();
    let mut current_keys = BTreeSet::new();
    for diagnostic in &report.packages {
        let key = state_key(context, &diagnostic.package);
        current_keys.insert(key.clone());
        if diagnostic.has_problem() {
            let previous = state.packages.get(&key);
            if previous != Some(&diagnostic.observation_key) {
                changed.push(diagnostic.clone());
            }
            state
                .packages
                .insert(key, diagnostic.observation_key.clone());
        } else {
            state.packages.remove(&key);
        }
    }
    if full_scan {
        let prefix = format!(
            "{}|{}|",
            context.manager.kind.label(),
            context.layout.root().display()
        );
        state
            .packages
            .retain(|key, _| !key.starts_with(&prefix) || current_keys.contains(key));
    }
    let _ = save_diagnostic_state(dirs, &state);
    changed
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Render a diagnostic as human-readable lines. Callers print them to stderr;
/// the function never runs anything.
pub fn render_diagnostic(diagnostic: &GlobalPackageDiagnostic) -> Vec<String> {
    let mut lines = Vec::new();
    let package = diagnostic.package.spec();
    let scripts = diagnostic
        .scripts
        .iter()
        .map(|script| script.label())
        .collect::<Vec<_>>()
        .join(", ");
    match &diagnostic.policy {
        GlobalScriptPolicy::Blocked { reason, source } => {
            if !diagnostic.scripts.is_empty() {
                lines.push(crate::t!(
                    "global.scripts.blocked",
                    package = package,
                    scripts = scripts,
                    reason = reason.describe(),
                    source = source.describe()
                ));
            }
        }
        GlobalScriptPolicy::Unknown { reason, locations } => {
            if !diagnostic.scripts.is_empty() {
                let locations = if locations.is_empty() {
                    String::new()
                } else {
                    format!(
                        " ({})",
                        locations
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                lines.push(crate::t!(
                    "global.scripts.unknown",
                    package = package,
                    scripts = scripts,
                    reason = render_reason(reason),
                    locations = locations
                ));
            }
        }
        GlobalScriptPolicy::Allowed { .. } => {}
    }
    for artifact in &diagnostic.artifacts {
        let state = match artifact.state {
            GlobalBinState::Present | GlobalBinState::Unknown => continue,
            GlobalBinState::Missing => crate::t!("global.scripts.state_missing"),
            GlobalBinState::ExeShellText => crate::t!("global.scripts.state_exe_shell"),
            GlobalBinState::Unreadable => crate::t!("global.scripts.state_unreadable"),
        };
        lines.push(crate::t!(
            "global.scripts.artifact",
            package = package,
            command = artifact.command,
            state = state,
            path = artifact.target.display()
        ));
    }
    for remedy in &diagnostic.remedies {
        match remedy {
            GlobalRemedy::NpmAllowUnverifiedSource => {
                lines.push(crate::t!("global.scripts.npm_allow_unverified"));
            }
            GlobalRemedy::NativePolicy {
                manager,
                location,
                entries,
                reinstall,
            } => {
                // The allow entry is a permission rule, not an install target.
                // Only a confirmed registry identity can be named as the spec
                // to reinstall; otherwise point at the original command.
                let entry = quote_permission_entry(&entries.join(","));
                match (manager, reinstall) {
                    (GlobalManagerKind::Npm, Some(spec)) => {
                        lines.push(crate::t!(
                            "global.scripts.npm_allow",
                            entry = entry,
                            spec = spec,
                            source = location.describe()
                        ));
                    }
                    (GlobalManagerKind::Npm, None) => {
                        lines.push(crate::t!(
                            "global.scripts.npm_allow_original",
                            entry = entry,
                            source = location.describe()
                        ));
                    }
                    (GlobalManagerKind::Pnpm, Some(spec)) => {
                        lines.push(crate::t!(
                            "global.scripts.pnpm_allow",
                            entry = entry,
                            spec = spec,
                            source = location.describe()
                        ));
                    }
                    (GlobalManagerKind::Pnpm, None) => {
                        lines.push(crate::t!(
                            "global.scripts.pnpm_allow_original",
                            entry = entry,
                            source = location.describe()
                        ));
                    }
                }
            }
            GlobalRemedy::NativeReinstall { manager, spec } => match manager {
                GlobalManagerKind::Npm => {
                    lines.push(crate::t!("global.scripts.reinstall_npm", spec = spec))
                }
                GlobalManagerKind::Pnpm => {
                    lines.push(crate::t!("global.scripts.reinstall_pnpm", spec = spec))
                }
            },
            GlobalRemedy::ReinstallOriginalSource { package } => lines.push(crate::t!(
                "global.scripts.reinstall_original",
                package = package
            )),
            GlobalRemedy::OsdkReinstall { tool, options } => {
                let options = options
                    .iter()
                    .map(|(key, value)| format!("-o {key}={value}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                lines.push(crate::t!(
                    "global.scripts.osdk_reinstall",
                    tool = tool,
                    options = options
                ));
            }
            GlobalRemedy::Inspect { locations, reason } => {
                let locations = locations
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(crate::t!(
                    "global.scripts.inspect",
                    reason = render_reason(reason),
                    locations = locations
                ));
            }
        }
    }
    lines
}

/// Keep a file permission (including spaces) one argument in POSIX shells and
/// PowerShell, the native Windows acceptance shell.
fn quote_permission_entry(value: &str) -> String {
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._/@:,".contains(&byte))
    {
        return value.to_string();
    }
    #[cfg(windows)]
    let escaped = value.replace('\'', "''");
    #[cfg(not(windows))]
    let escaped = value.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// Translate explanations at the display boundary. The stored English reason
/// remains unchanged, so changing the UI language does not reset dedup keys.
fn render_reason(reason: &str) -> String {
    let key = match reason {
        "ignore-scripts overrides every allow entry" => "global.scripts.inspect_ignore",
        "the effective script policy could not be determined" => "global.scripts.inspect_unknown",
        "the resolved source could not be verified for an allow-scripts entry" => {
            "global.scripts.inspect_unverified_source"
        }
        "one or more package-manager config files could not be read" => {
            "global.scripts.inspect_unreadable"
        }
        "the pnpm global workspace build rules could not be fully resolved" => {
            "global.scripts.inspect_pnpm_workspace"
        }
        _ => {
            if let Some(raw) = reason
                .strip_prefix("unrecognized build policy `")
                .and_then(|value| value.strip_suffix('`'))
            {
                return crate::t!("global.scripts.inspect_build_policy", raw = raw);
            }
            for manager in ["npm", "pnpm"] {
                if let Some(path) = reason
                    .strip_prefix(&format!("the {manager} version of "))
                    .and_then(|value| value.strip_suffix(" could not be read"))
                {
                    return crate::t!(
                        "global.scripts.inspect_manager",
                        manager = manager,
                        path = path
                    );
                }
            }
            if let Some(package) =
                reason
                    .strip_prefix("the resolved source of ")
                    .and_then(|value| {
                        value.strip_suffix(" could not be verified against allow-scripts")
                    })
            {
                return crate::t!("global.scripts.inspect_source", package = package);
            }
            if let Some(package) = reason.strip_prefix("reinstall ").and_then(|value| value.strip_suffix(
                " through osdk with the same original source; osdk cannot reconstruct it from the install receipt",
            )) {
                return crate::t!("global.scripts.inspect_original", package = package);
            }
            return reason.to_string();
        }
    };
    crate::t!(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_scanner_keeps_bad_packages_unknown_in_npm_and_pnpm_layouts() {
        for pnpm in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let prefix = npm_prefix(temp.path());
            let modules_dir = if pnpm {
                prefix.join("global/5/node_modules")
            } else {
                modules(&prefix)
            };
            write_package(
                &modules_dir.join("@scope/good"),
                "@scope/good",
                "1.0.0",
                &[("postinstall", "node setup.js")],
                &[],
            );
            for (key, bin) in [
                ("bad-shape", serde_json::json!({"bad":42})),
                ("bad-path", serde_json::json!({"bad":"..\\outside"})),
            ] {
                let root = modules_dir.join(key);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(
                    root.join("package.json"),
                    serde_json::json!({"name":key,"version":"1.0.0","bin":bin}).to_string(),
                )
                .unwrap();
            }
            let home = temp.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let mut ctx = npm_blocked_context(temp.path(), prefix.clone(), &home);
            if pnpm {
                ctx.layout = GlobalPackageLayout::PnpmHome { home: prefix };
            }
            let report = inspect_global_packages(&ctx, &GlobalPackageScope::all());
            assert_eq!(report.packages.len(), 1, "{pnpm}");
            assert_eq!(report.packages[0].package.install_key, "@scope/good");
            assert_eq!(report.packages[0].scripts, [InstallScriptKind::Postinstall]);
            assert!(report.packages[0].artifacts.is_empty());
            assert_eq!(report.unknowns.len(), 2, "{pnpm}: {:?}", report.unknowns);
            assert!(report
                .unknowns
                .iter()
                .any(|error| error.contains("bad-shape")));
            assert!(report
                .unknowns
                .iter()
                .any(|error| error.contains("bad-path")));
            let scoped =
                inspect_global_packages(&ctx, &GlobalPackageScope::named(["@scope/good".into()]));
            assert_eq!(scoped.packages.len(), 1);
            assert!(scoped.unknowns.is_empty());
        }
    }

    fn context(
        kind: GlobalManagerKind,
        version: Option<&str>,
        env: &[(&str, &str)],
    ) -> GlobalDiagnosticContext {
        GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind,
                version: version.map(str::to_string),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: PathBuf::from("/work"),
            child_env: env
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            layout: GlobalPackageLayout::NpmPrefix {
                prefix: PathBuf::from("/data/global/npm"),
            },
        }
    }

    fn write_package(
        root: &Path,
        name: &str,
        version: &str,
        scripts: &[(&str, &str)],
        bins: &[(&str, &str)],
    ) {
        std::fs::create_dir_all(root).unwrap();
        let scripts = scripts
            .iter()
            .map(|(key, value)| format!("\"{key}\":\"{value}\""))
            .collect::<Vec<_>>()
            .join(",");
        let bins = bins
            .iter()
            .map(|(key, value)| format!("\"{key}\":\"{value}\""))
            .collect::<Vec<_>>()
            .join(",");
        std::fs::write(
            root.join("package.json"),
            format!(
                "{{\"name\":\"{name}\",\"version\":\"{version}\",\"scripts\":{{{scripts}}},\"bin\":{{{bins}}}}}"
            ),
        )
        .unwrap();
    }

    fn npm_prefix(temp: &Path) -> PathBuf {
        temp.join("global/npm")
    }

    fn modules(prefix: &Path) -> PathBuf {
        prefix.join(if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        })
    }

    #[test]
    fn blocked_policy_is_reported_separately_from_artifacts() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        write_npm_lock(
            &prefix,
            "pkg",
            "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz",
        );
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: vec!["pkg".into()],
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::from([("HOME".into(), home.display().to_string())]),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert_eq!(report.packages.len(), 1);
        let diagnostic = &report.packages[0];
        assert!(diagnostic.policy.is_blocked());
        assert_eq!(diagnostic.scripts, vec![InstallScriptKind::Postinstall]);
        assert!(diagnostic.has_problem());
        assert!(diagnostic
            .artifacts
            .iter()
            .all(|artifact| artifact.state == GlobalBinState::Present));
        let lines = render_diagnostic(diagnostic);
        assert!(lines.iter().any(|line| line.contains("postinstall")));
        assert!(lines
            .iter()
            .any(|line| line.contains("--allow-scripts=pkg")));
    }

    fn npm_blocked_context(temp: &Path, prefix: PathBuf, home: &Path) -> GlobalDiagnosticContext {
        GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: vec!["pkg".into()],
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.to_path_buf(),
            child_env: BTreeMap::from([("HOME".into(), home.display().to_string())]),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        }
    }

    #[test]
    fn allow_remedy_names_the_reinstall_target_only_for_registry_packages() {
        // Registry identity: the copied command must both allow the scripts and
        // reinstall the diagnosed package; a bare allow flag installs nothing.
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        std::fs::write(
            modules(&prefix).join(".package-lock.json"),
            r#"{"packages":{"node_modules/pkg":{"resolved":"https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz"}}}"#,
        )
        .unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let context = npm_blocked_context(temp.path(), prefix, &home);
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        let diagnostic = &report.packages[0];
        assert_eq!(diagnostic.package.source, GlobalPackageSource::Registry);
        let text = render_diagnostic(diagnostic).join("\n");
        assert!(
            text.contains("npm install -g --allow-scripts=pkg pkg@1.0.0"),
            "{text}"
        );

        // Local tarball identity: osdk cannot invent a registry target, so the
        // remedy only tells the user to add the flag to the original command.
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        std::fs::write(
            modules(&prefix).join(".package-lock.json"),
            r#"{"packages":{"node_modules/pkg":{"resolved":"file:../pkg-1.0.0.tgz"}}}"#,
        )
        .unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let context = npm_blocked_context(temp.path(), prefix, &home);
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        let diagnostic = &report.packages[0];
        assert_eq!(diagnostic.package.source, GlobalPackageSource::Local);
        let text = render_diagnostic(diagnostic).join("\n");
        assert!(
            text.contains(
                "add --allow-scripts=file:../pkg-1.0.0.tgz to the original global install command"
            ),
            "{text}"
        );
        assert!(!text.contains("npm install -g --allow-scripts"), "{text}");
    }

    #[test]
    fn npm_unknown_source_keeps_the_original_command_in_blocked_and_unknown_policy() {
        for config in ["", "allow-scripts=pkg\n"] {
            let temp = tempfile::tempdir().unwrap();
            let prefix = npm_prefix(temp.path());
            let root = modules(&prefix).join("pkg");
            write_package(
                &root,
                "pkg",
                "1.0.0",
                &[("postinstall", "node install.js")],
                &[("pkg", "cli.js")],
            );
            std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
            let home = temp.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join(".npmrc"), config).unwrap();
            let context = npm_blocked_context(temp.path(), prefix, &home);
            let report = inspect_global_packages(&context, &GlobalPackageScope::all());
            let diagnostic = &report.packages[0];
            assert_eq!(diagnostic.package.source, GlobalPackageSource::Unknown);
            if config.is_empty() {
                assert!(diagnostic.policy.is_blocked());
            } else {
                assert!(matches!(
                    diagnostic.policy,
                    GlobalScriptPolicy::Unknown { .. }
                ));
            }
            let text = render_diagnostic(diagnostic).join("\n");
            assert!(text.contains("add --allow-scripts=<SOURCE>"), "{text}");
            assert!(text.contains("original global install command"), "{text}");
            assert!(text.contains(".package-lock.json"), "{text}");
            assert!(!text.contains("--allow-scripts=pkg"), "{text}");
            assert!(!text.contains("npm install -g"), "{text}");
            assert!(!text.contains("npm config set"), "{text}");
        }
    }

    #[test]
    fn pnpm_allow_remedy_uses_add_g_with_the_target() {
        let location = GlobalPolicySource::GlobalConfig(PathBuf::from("/home/me/.config/pnpm/rc"));
        let context = context(GlobalManagerKind::Pnpm, Some("11.28.5"), &[]);
        let render = |source| {
            let package = GlobalPackageIdentity {
                install_key: "pkg".into(),
                display_name: "pkg".into(),
                version: Some("2.0.0".into()),
                resolved_identity: Some("pkg@2.0.0".into()),
                source,
                root: PathBuf::from("/pkg"),
            };
            let policy = GlobalScriptPolicy::Blocked {
                reason: GlobalBlockReason::BuildsNotApproved,
                source: location.clone(),
            };
            let diagnostic = GlobalPackageDiagnostic {
                remedies: remedies(&context, &package, &policy, &[], None),
                package,
                scripts: vec![InstallScriptKind::Install],
                policy,
                artifacts: Vec::new(),
                observation_key: String::new(),
            };
            render_diagnostic(&diagnostic).join("\n")
        };
        let registry = render(GlobalPackageSource::Registry);
        assert!(
            registry.contains("pnpm add -g --allow-build=pkg pkg@2.0.0"),
            "{registry}"
        );
        let local = render(GlobalPackageSource::Local);
        assert!(
            local.contains("add --allow-build=pkg to the original global install command"),
            "{local}"
        );
        assert!(!local.contains("pnpm add -g --allow-build"), "{local}");
    }

    #[test]
    fn npm_registry_remedy_uses_the_resolved_version() {
        let context = context(GlobalManagerKind::Npm, Some("12.1.0"), &[]);
        let package = GlobalPackageIdentity {
            install_key: "real".into(),
            display_name: "real".into(),
            version: Some("9.9.9".into()),
            resolved_identity: Some("https://registry.npmjs.org/real/-/real-1.0.0.tgz".into()),
            source: GlobalPackageSource::Registry,
            root: PathBuf::from("/pkg"),
        };
        let policy = GlobalScriptPolicy::Blocked {
            reason: GlobalBlockReason::NotAllowListed,
            source: GlobalPolicySource::Default,
        };
        let remedies = remedies(&context, &package, &policy, &[], None);
        match &remedies[0] {
            GlobalRemedy::NativePolicy {
                entries, reinstall, ..
            } => {
                assert_eq!(entries, &["real"]);
                assert_eq!(reinstall.as_deref(), Some("real@1.0.0"));
            }
            other => panic!("unexpected remedy: {other:?}"),
        }
    }

    fn osdk_context(prefix: PathBuf) -> GlobalDiagnosticContext {
        GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: None,
                executable: prefix.clone(),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Other,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: PathBuf::from("/work"),
            child_env: BTreeMap::new(),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        }
    }

    #[test]
    fn requested_policy_receipt_identity_round_trips() {
        for (policy, identity) in [
            (GlobalRequestedPolicy::Deny, "deny"),
            (GlobalRequestedPolicy::AllowAll, "allow-all"),
            (
                GlobalRequestedPolicy::Packages(vec!["@scope/a".into(), "b".into()]),
                "packages:@scope/a,b",
            ),
        ] {
            assert_eq!(policy.receipt_identity(), identity);
            assert_eq!(GlobalRequestedPolicy::from_receipt(identity), policy);
        }
        assert_eq!(
            GlobalRequestedPolicy::from_receipt(" DENY "),
            GlobalRequestedPolicy::Deny
        );
        assert_eq!(
            GlobalRequestedPolicy::from_receipt(" ALLOW-ALL "),
            GlobalRequestedPolicy::AllowAll
        );
        assert_eq!(
            GlobalRequestedPolicy::from_receipt(" packages: @scope/a, ,b "),
            GlobalRequestedPolicy::Packages(vec!["@scope/a".into(), "b".into()])
        );
        for raw in ["", "packages:", "packages: ,", "future-policy"] {
            assert_eq!(
                GlobalRequestedPolicy::from_receipt(raw),
                GlobalRequestedPolicy::Unknown(format!(
                    "unrecognized build policy `{}`",
                    raw.trim()
                ))
            );
        }
    }

    #[test]
    fn policy_sources_display_windows_paths_without_verbatim_prefixes() {
        let long_path = format!(r"C:\{}npmrc", "中文 目录\\".repeat(40));
        for (raw, expected) in [
            (
                r"\\?\C:\用户 空格\npmrc".to_string(),
                r"C:\用户 空格\npmrc".to_string(),
            ),
            (
                r"\\?\UNC\server\share\npmrc".to_string(),
                r"\\server\share\npmrc".to_string(),
            ),
            (format!(r"\\?\{long_path}"), long_path),
            ("/tmp/npmrc".to_string(), "/tmp/npmrc".to_string()),
        ] {
            let path = PathBuf::from(raw);
            for source in [
                GlobalPolicySource::UserConfig(path.clone()),
                GlobalPolicySource::GlobalConfig(path.clone()),
                GlobalPolicySource::BuiltinConfig(path.clone()),
            ] {
                let description = source.describe();
                assert!(!description.starts_with(r"\\?\"), "{description}");
                assert_eq!(description, expected);
            }
        }
    }

    fn osdk_policy(requested: GlobalRequestedPolicy) -> OsdkInstallPolicy {
        OsdkInstallPolicy {
            tool: "npm:pkg".into(),
            requested,
        }
    }

    fn osdk_install(temp: &Path) -> (PathBuf, GlobalDiagnosticContext) {
        let prefix = npm_prefix(temp);
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let context = osdk_context(prefix);
        (root, context)
    }

    #[test]
    fn osdk_deny_policy_recommends_reinstall_through_osdk() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, context) = osdk_install(temp.path());
        let report = inspect_osdk_global_packages(
            &context,
            &osdk_policy(GlobalRequestedPolicy::Deny),
            &GlobalPackageScope::all(),
        );
        assert_eq!(report.packages.len(), 1);
        let diagnostic = &report.packages[0];
        assert!(diagnostic.policy.is_blocked());
        assert!(diagnostic.has_problem());
        let (tool, options) = diagnostic
            .remedies
            .iter()
            .find_map(|remedy| match remedy {
                GlobalRemedy::OsdkReinstall { tool, options } => {
                    Some((tool.clone(), options.clone()))
                }
                _ => None,
            })
            .expect("an osdk reinstall remedy");
        assert_eq!(tool, "npm:pkg");
        assert_eq!(
            options.get("allow_builds").map(String::as_str),
            Some("true")
        );
        let lines = render_diagnostic(diagnostic);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("osdk use -g npm:pkg")
                    && line.contains("allow_builds=true"))
        );
        // The isolated install never reads the user's npmrc, so a native
        // `npm config set` would not change it.
        assert!(lines.iter().all(|line| !line.contains("npm config set")));
    }

    #[test]
    fn osdk_allow_all_policy_is_quiet() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, context) = osdk_install(temp.path());
        let report = inspect_osdk_global_packages(
            &context,
            &osdk_policy(GlobalRequestedPolicy::AllowAll),
            &GlobalPackageScope::all(),
        );
        assert!(!report.packages[0].has_problem());
        assert!(report.packages[0].remedies.is_empty());
    }

    #[test]
    fn osdk_package_allowlist_widens_existing_entries() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, context) = osdk_install(temp.path());
        let report = inspect_osdk_global_packages(
            &context,
            &osdk_policy(GlobalRequestedPolicy::Packages(vec!["other".into()])),
            &GlobalPackageScope::all(),
        );
        let diagnostic = &report.packages[0];
        assert!(diagnostic.policy.is_blocked());
        let options = diagnostic
            .remedies
            .iter()
            .find_map(|remedy| match remedy {
                GlobalRemedy::OsdkReinstall { options, .. } => Some(options.clone()),
                _ => None,
            })
            .expect("an osdk reinstall remedy");
        // Keep the entry the user already allowed and add this package; do not
        // widen the whole install to allow-all.
        assert_eq!(
            options.get("allow_builds").map(String::as_str),
            Some("other,pkg")
        );
    }

    #[test]
    fn osdk_package_allowlist_is_preserved_for_artifact_problems() {
        let temp = tempfile::tempdir().unwrap();
        let (root, context) = osdk_install(temp.path());
        // The policy already allows this package; only the declared bin target
        // is missing.
        std::fs::remove_file(root.join("cli.js")).unwrap();
        let report = inspect_osdk_global_packages(
            &context,
            &osdk_policy(GlobalRequestedPolicy::Packages(vec!["pkg".into()])),
            &GlobalPackageScope::all(),
        );
        let diagnostic = &report.packages[0];
        assert!(matches!(
            &diagnostic.policy,
            GlobalScriptPolicy::Allowed { .. }
        ));
        assert!(diagnostic.has_problem());
        let options = diagnostic
            .remedies
            .iter()
            .find_map(|remedy| match remedy {
                GlobalRemedy::OsdkReinstall { options, .. } => Some(options.clone()),
                _ => None,
            })
            .expect("an osdk reinstall remedy");
        // Keep the grant the user already chose; a broken artifact is not a
        // reason to allow the whole dependency graph.
        assert_eq!(options.get("allow_builds").map(String::as_str), Some("pkg"));
        let text = render_diagnostic(diagnostic).join("\n");
        assert!(!text.contains("allow_builds=true"), "{text}");
    }

    #[test]
    fn osdk_local_source_does_not_recommend_registry_reinstall() {
        let temp = tempfile::tempdir().unwrap();
        let (root, context) = osdk_install(temp.path());
        let lock = serde_json::json!({
            "packages": {
                "node_modules/pkg": {
                    "resolved": format!("file:{}", root.join("pkg.tgz").display()),
                },
            },
        })
        .to_string();
        std::fs::write(
            modules(context.layout.root()).join(".package-lock.json"),
            lock,
        )
        .unwrap();
        let report = inspect_osdk_global_packages(
            &context,
            &osdk_policy(GlobalRequestedPolicy::Deny),
            &GlobalPackageScope::all(),
        );
        let diagnostic = &report.packages[0];
        assert_eq!(diagnostic.package.source, GlobalPackageSource::Local);
        assert!(diagnostic
            .remedies
            .iter()
            .all(|remedy| !matches!(remedy, GlobalRemedy::OsdkReinstall { .. })));
        assert!(diagnostic
            .remedies
            .iter()
            .any(|remedy| matches!(remedy, GlobalRemedy::Inspect { .. })));
    }

    #[test]
    fn osdk_unknown_receipt_policy_stays_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, context) = osdk_install(temp.path());
        let report = inspect_osdk_global_packages(
            &context,
            &osdk_policy(GlobalRequestedPolicy::Unknown("future policy".into())),
            &GlobalPackageScope::all(),
        );
        let diagnostic = &report.packages[0];
        assert!(diagnostic.policy.is_unknown());
        assert!(diagnostic.has_problem());
        assert!(diagnostic
            .remedies
            .iter()
            .any(|remedy| matches!(remedy, GlobalRemedy::Inspect { .. })));
    }

    #[test]
    fn npm_allow_scripts_in_user_config_covers_package() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        // npm 12 matches `allow-scripts` against the resolved source, so the
        // fixture must carry the lockfile entry a real global install writes.
        std::fs::write(
            modules(&prefix).join(".package-lock.json"),
            r#"{"packages":{"node_modules/pkg":{"resolved":"https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz"}}}"#,
        )
        .unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".npmrc"), "allow-scripts=pkg\n").unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::from([("HOME".into(), home.display().to_string())]),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(!report.packages[0].policy.is_blocked());
        assert!(!report.packages[0].has_problem());
    }

    #[test]
    fn npmrc_expands_environment_placeholders() {
        let env = BTreeMap::from([("CUSTOM_NPMRC".to_string(), "/tmp/custom".to_string())]);
        let values =
            parse_npmrc("globalconfig=${CUSTOM_NPMRC}\nignore-scripts=true\n", &env).unwrap();
        assert_eq!(
            values.get("globalconfig").map(String::as_str),
            Some("/tmp/custom")
        );
        // An unresolved placeholder makes npm fail to load the file.
        assert!(parse_npmrc("globalconfig=${MISSING}\n", &env).is_none());
        assert_eq!(expand_env("${MISSING?}", &env).as_deref(), Some(""));
        assert_eq!(
            expand_env(r"\${MISSING}", &env).as_deref(),
            Some("${MISSING}")
        );
        assert_eq!(
            expand_env(r"\\${CUSTOM_NPMRC}", &env).as_deref(),
            Some(r"\/tmp/custom")
        );
        assert_eq!(expand_env("${custom_npmrc}", &env).is_some(), cfg!(windows));
    }

    #[test]
    fn npmrc_preserves_malformed_and_escaped_placeholders() {
        let env = BTreeMap::from([("A".to_string(), "值".to_string())]);
        for (input, expected) in [
            (r"${A}${MISSING?}${A?}", "值值"),
            (r"\\\${MISSING?}", r"\${MISSING?}"),
            (r"\\\\${A}", r"\\值"),
            ("${outer${A}}", "${outer值}"),
            ("${}${?}${A??}${A", "${}${?}${A??}${A"),
        ] {
            assert_eq!(
                expand_env(input, &env).as_deref(),
                Some(expected),
                "{input}"
            );
        }
        assert_eq!(expand_env(r"\\${MISSING}", &env), None);
    }

    #[test]
    fn builtin_npmrc_selects_user_and_global_layers_with_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let npm = temp.path().join("tools/npm");
        std::fs::create_dir_all(npm.join("bin")).unwrap();
        std::fs::write(
            npm.join("package.json"),
            r#"{"name":"npm","version":"11.16.0"}"#,
        )
        .unwrap();
        let executable = npm.join("bin/npm-cli.js");
        std::fs::write(&executable, "").unwrap();
        let user = temp.path().join("selected-user.npmrc");
        let global = temp.path().join("selected-global.npmrc");
        let builtin_global = temp.path().join("builtin-global.npmrc");
        std::fs::write(&user, format!("globalconfig={}\n", global.display())).unwrap();
        std::fs::write(&global, "ignore-scripts=true\n").unwrap();
        std::fs::write(
            npm.join("npmrc"),
            format!(
                "userconfig=${{SELECTED_USER}}\nglobalconfig={}\n",
                builtin_global.display()
            ),
        )
        .unwrap();
        let mut context = installed_context(temp.path(), &prefix, &home);
        context.manager.executable = executable;
        context
            .child_env
            .insert("SELECTED_USER".into(), user.display().to_string());
        let paths = config_files(&context)
            .into_iter()
            .map(|(_, path)| path)
            .collect::<Vec<_>>();
        // Only the built-in npmrc follows the canonical executable path.
        let builtin = dunce::canonicalize(&npm).unwrap().join("npmrc");
        assert_eq!(paths, [user.clone(), global, builtin]);
        let config = config_layers(&context);
        assert!(matches!(
            lookup_bool(&config.layers, "ignore-scripts"),
            Some((true, GlobalPolicySource::GlobalConfig(_)))
        ));
        // Explicit CLI and environment paths retain priority over builtin.
        let explicit = temp.path().join("explicit.npmrc");
        std::fs::write(&explicit, "ignore-scripts=false\n").unwrap();
        context.child_env.insert(
            "npm_config_userconfig".into(),
            explicit.display().to_string(),
        );
        assert_eq!(config_files(&context)[0].1, explicit);
        context.invocation.config_args = vec!["--userconfig".into(), user.display().to_string()];
        assert_eq!(config_files(&context)[0].1, user);
    }

    /// npm lets the user npmrc redirect `globalconfig`. The diagnosis must read
    /// the file npm would use, not the default `<prefix>/etc/npmrc`.
    #[test]
    fn user_npmrc_globalconfig_redirect_is_followed() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let custom = temp.path().join("custom-npmrc");
        std::fs::write(&custom, "ignore-scripts=true\n").unwrap();
        std::fs::write(home.join(".npmrc"), "globalconfig=${CUSTOM_NPMRC}\n").unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                // npm 10 runs scripts by default, so only the redirected
                // `ignore-scripts` can explain a blocked result.
                kind: GlobalManagerKind::Npm,
                version: Some("10.9.9".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::from([
                ("HOME".to_string(), home.display().to_string()),
                ("CUSTOM_NPMRC".to_string(), custom.display().to_string()),
            ]),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        match &report.packages[0].policy {
            GlobalScriptPolicy::Blocked { reason, source } => {
                assert_eq!(reason, &GlobalBlockReason::IgnoreScripts);
                assert_eq!(source, &GlobalPolicySource::GlobalConfig(custom.clone()));
            }
            other => panic!("unexpected policy: {other:?}"),
        }
    }

    /// A placeholder that cannot be resolved leaves the effective policy
    /// unknown, with the file that could not be read.
    #[test]
    fn unresolved_npmrc_placeholder_is_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let user_npmrc = home.join(".npmrc");
        std::fs::write(&user_npmrc, "allow-scripts=${MISSING_TOKEN}\n").unwrap();
        let context = installed_context(temp.path(), &prefix, &home);
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        match &report.packages[0].policy {
            GlobalScriptPolicy::Unknown { locations, .. } => {
                assert!(locations.contains(&user_npmrc), "{locations:?}");
            }
            other => panic!("unexpected policy: {other:?}"),
        }
    }

    fn write_npm_lock(prefix: &Path, install_key: &str, resolved: &str) {
        // Build the lock through serde_json so a Windows path in `resolved` is
        // escaped the way npm writes it. Interpolating the raw string turns
        // `C:\...` into an invalid JSON escape and the lock becomes unreadable.
        let mut packages = serde_json::Map::new();
        packages.insert(
            format!("node_modules/{install_key}"),
            serde_json::json!({ "resolved": resolved }),
        );
        let lock = serde_json::json!({ "packages": packages });
        std::fs::write(
            modules(prefix).join(".package-lock.json"),
            serde_json::to_vec(&lock).unwrap(),
        )
        .unwrap();
    }

    /// npm 12's `matchFileOrDir` compares the resolved file/directory source,
    /// not the manifest name. A tarball installed as `file:` is allowed only by
    /// its path entry; the bare package name does not match it.
    #[test]
    fn npm_twelve_matches_a_local_tarball_by_its_path_not_its_name() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let tarball = temp.path().join("pkg-1.0.0.tgz");
        std::fs::write(&tarball, b"not a real archive").unwrap();
        write_npm_lock(&prefix, "pkg", &format!("file:{}", tarball.display()));
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let context = installed_context(temp.path(), &prefix, &home);

        // The bare name would cover a registry package but not a local one.
        std::fs::write(home.join(".npmrc"), "allow-scripts=pkg\n").unwrap();
        let by_name = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(
            by_name.packages[0].policy.is_blocked(),
            "{:?}",
            by_name.packages[0].policy
        );
        let hint = render_diagnostic(&by_name.packages[0]).join("\n");
        assert!(
            hint.contains(&format!(
                "--allow-scripts={}",
                quote_permission_entry(&format!("file:{}", tarball.display()))
            )),
            "{hint}"
        );
        assert!(!hint.contains("--allow-scripts=pkg"), "{hint}");

        // npm 12 stores a `file:` install with a `file:` resolved source, so the
        // matching allow entry is the absolute path.
        std::fs::write(
            home.join(".npmrc"),
            format!("allow-scripts=file:{}\n", tarball.display()),
        )
        .unwrap();
        let by_path = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(
            matches!(
                by_path.packages[0].policy,
                GlobalScriptPolicy::Allowed { .. }
            ),
            "{:?}",
            by_path.packages[0].policy
        );
    }

    /// A registry install carries a tarball URL in `.package-lock.json`. npm 12
    /// trusts the name and version from that URL, so an alias install is
    /// allowed by the real package name, never by the alias it was installed as.
    #[test]
    fn npm_twelve_matches_registry_urls_and_ignores_the_alias_name() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("alias");
        write_package(
            &root,
            "real",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("alias", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        write_npm_lock(
            &prefix,
            "alias",
            "https://registry.npmjs.org/real/-/real-1.0.0.tgz",
        );
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let context = installed_context(temp.path(), &prefix, &home);

        std::fs::write(home.join(".npmrc"), "allow-scripts=alias\n").unwrap();
        let by_alias = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(
            by_alias.packages[0].policy.is_blocked(),
            "{:?}",
            by_alias.packages[0].policy
        );
        let hint = render_diagnostic(&by_alias.packages[0]).join("\n");
        assert!(hint.contains("--allow-scripts=real"), "{hint}");
        assert!(!hint.contains("--allow-scripts=alias"), "{hint}");

        std::fs::write(home.join(".npmrc"), "allow-scripts=real@1.0.0\n").unwrap();
        let by_real = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(
            matches!(
                by_real.packages[0].policy,
                GlobalScriptPolicy::Allowed { .. }
            ),
            "{:?}",
            by_real.packages[0].policy
        );
    }

    /// When the resolved source is missing, a name match is not an allow: npm
    /// 12 fails closed, so the honest answer is Unknown, not Blocked or Allowed.
    #[test]
    fn npm_twelve_reports_unknown_when_the_resolved_source_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".npmrc"), "allow-scripts=pkg\n").unwrap();
        let context = installed_context(temp.path(), &prefix, &home);
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(
            matches!(
                report.packages[0].policy,
                GlobalScriptPolicy::Unknown { .. }
            ),
            "{:?}",
            report.packages[0].policy
        );
        assert!(report.packages[0]
            .remedies
            .iter()
            .any(|remedy| matches!(remedy, GlobalRemedy::Inspect { .. })));
    }

    #[test]
    fn npm_twelve_reports_unknown_for_an_unsupported_source() {
        let package = GlobalPackageIdentity {
            install_key: "pkg".into(),
            display_name: "pkg".into(),
            version: Some("1.0.0".into()),
            resolved_identity: Some("git+ssh://git@example.invalid/pkg#abc123".into()),
            source: GlobalPackageSource::Unknown,
            root: PathBuf::from("/pkg"),
        };
        assert_eq!(
            npm_allow_scripts_coverage(
                &["git+ssh://git@example.invalid/pkg#abc123".into()],
                &package,
                Path::new("/work")
            ),
            AllowCoverage::Unknown,
        );
        assert!(npm_allow_entry(&package).is_none());
    }

    /// A link resolves to its target directory and a remote tarball to its URL;
    /// both are matched by that source, never by the package name.
    #[test]
    fn npm_twelve_matches_links_and_remote_tarballs_by_resolved_source() {
        let cwd = Path::new("/work");
        let link = GlobalPackageIdentity {
            install_key: "tool".into(),
            display_name: "tool".into(),
            version: Some("1.0.0".into()),
            resolved_identity: Some("/work/tool-src".into()),
            source: GlobalPackageSource::Link,
            root: PathBuf::from("/global/npm/lib/node_modules/tool"),
        };
        assert_eq!(
            npm_allow_scripts_coverage(&["file:/work/tool-src".into()], &link, cwd),
            AllowCoverage::Covered
        );
        assert_eq!(
            npm_allow_scripts_coverage(&["tool".into()], &link, cwd),
            AllowCoverage::NotCovered
        );

        let remote = GlobalPackageIdentity {
            resolved_identity: Some("https://example.com/tool-1.0.0.tgz".into()),
            source: GlobalPackageSource::Remote,
            ..link.clone()
        };
        assert_eq!(
            npm_allow_scripts_coverage(
                &["https://example.com/tool-1.0.0.tgz".into()],
                &remote,
                cwd
            ),
            AllowCoverage::Covered
        );
        assert_eq!(
            npm_allow_scripts_coverage(&["tool".into()], &remote, cwd),
            AllowCoverage::NotCovered
        );
    }

    #[test]
    fn ignore_scripts_wins_over_allow_list() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".npmrc"),
            "allow-scripts=pkg\nignore-scripts=true\n",
        )
        .unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::from([("HOME".into(), home.display().to_string())]),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        match &report.packages[0].policy {
            GlobalScriptPolicy::Blocked { reason, .. } => {
                assert_eq!(reason, &GlobalBlockReason::IgnoreScripts);
            }
            other => panic!("unexpected policy: {other:?}"),
        }
    }

    #[test]
    fn npm_before_twelve_allows_scripts_by_default() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("11.16.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::new(),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(matches!(
            report.packages[0].policy,
            GlobalScriptPolicy::Allowed { .. }
        ));
        assert!(!report.packages[0].has_problem());
    }

    #[test]
    fn exe_shell_text_is_an_artifact_problem_even_when_policy_allows() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "bin/pkg.exe")],
        );
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/pkg.exe"), b"#!/bin/sh\nexit 0\n").unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("11.16.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::new(),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        let diagnostic = &report.packages[0];
        assert!(matches!(
            diagnostic.policy,
            GlobalScriptPolicy::Allowed { .. }
        ));
        assert!(diagnostic.has_problem());
        assert_eq!(diagnostic.artifacts[0].state, GlobalBinState::ExeShellText);
    }

    #[test]
    fn missing_bin_target_is_reported_without_claiming_script_failure() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = npm_prefix(temp.path());
        let root = modules(&prefix).join("pkg");
        write_package(&root, "pkg", "1.0.0", &[], &[("pkg", "cli.js")]);
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("11.16.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::new(),
            layout: GlobalPackageLayout::NpmPrefix { prefix },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        let diagnostic = &report.packages[0];
        assert!(diagnostic.scripts.is_empty());
        assert!(diagnostic.has_problem());
        assert_eq!(diagnostic.artifacts[0].state, GlobalBinState::Missing);
    }

    #[test]
    fn scoped_allow_entry_matches_its_listed_versions() {
        let package = GlobalPackageIdentity {
            install_key: "@scope/pkg".into(),
            display_name: "@scope/pkg".into(),
            version: Some("1.2.3".into()),
            resolved_identity: Some("@scope/pkg@1.2.3".into()),
            source: GlobalPackageSource::Registry,
            root: PathBuf::from("/pkg"),
        };
        assert!(name_entry_matches("@scope/pkg", &package));
        assert!(name_entry_matches("@scope/pkg@*", &package));
        assert!(name_entry_matches("@scope/pkg@", &package));
        assert!(name_entry_matches("@scope/pkg@1.2.3", &package));
        assert!(name_entry_matches("@scope/pkg@1.2.3 || 1.2.4", &package));
        assert!(!name_entry_matches("@scope/pkg@1.2.4 || 1.2.5", &package));
        assert!(!name_entry_matches(
            "@scope/pkg@1.2.3 || @scope/pkg@1.2.4",
            &package
        ));
        assert!(!name_entry_matches("@scope/pkg@^1.2.3", &package));
        assert!(!name_entry_matches("@scope/pkg@1.2.4", &package));
        assert!(!name_entry_matches("@scope/pkg@latest", &package));
        assert!(!name_entry_matches("other", &package));
    }

    #[test]
    fn npm_twelve_exact_version_disjunction_matches_only_listed_versions() {
        let package = GlobalPackageIdentity {
            install_key: "pkg".into(),
            display_name: "pkg".into(),
            version: Some("1.1.0".into()),
            resolved_identity: Some("pkg@1.1.0".into()),
            source: GlobalPackageSource::Registry,
            root: PathBuf::from("/pkg"),
        };
        // npm 12 accepts exact versions joined by `||`; the spelling is
        // `pkg@1.0.0 || 1.1.0`, not `pkg@1.0.0 || pkg@1.1.0`.
        assert!(name_entry_matches("pkg@1.0.0 || 1.1.0", &package));
        assert!(name_entry_matches("pkg@v1.0.0 || v1.1.0", &package));
        assert!(name_entry_matches("pkg@1.0.0 || 1.1.0+build.5", &package));
        assert!(!name_entry_matches("pkg@1.0.0 || 1.2.0", &package));
        assert!(!name_entry_matches("pkg@1.0.0 || pkg@1.1.0", &package));
        assert!(!name_entry_matches("pkg@1.0.0 || ^1.1.0", &package));
        assert!(!name_entry_matches("pkg@1.0.0 ||", &package));
    }

    #[test]
    fn allow_list_splits_on_commas_only_like_npm_twelve() {
        let entries = split_allow_list("pkg-a, pkg-b\npkg-c");
        assert_eq!(entries, vec!["pkg-a", "pkg-b\npkg-c"]);
    }

    #[test]
    fn manager_version_reads_node_bundled_npm_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let write_npm = |dir: &Path, version: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("package.json"),
                format!(r#"{{"name":"npm","version":"{version}"}}"#),
            )
            .unwrap();
        };
        // Unix: `<node>/bin/npm` next to `<node>/lib/node_modules/npm`.
        let unix_node = root.join("unix");
        std::fs::create_dir_all(unix_node.join("bin")).unwrap();
        std::fs::write(unix_node.join("bin/npm"), "").unwrap();
        write_npm(&unix_node.join("lib/node_modules/npm"), "12.1.0");
        assert_eq!(
            manager_version_from_executable(&unix_node.join("bin/npm"), GlobalManagerKind::Npm)
                .as_deref(),
            Some("12.1.0")
        );
        // Windows: `<node>/npm.cmd` next to `<node>/node_modules/npm`.
        let windows_node = root.join("windows");
        std::fs::create_dir_all(&windows_node).unwrap();
        std::fs::write(windows_node.join("npm.cmd"), "").unwrap();
        write_npm(&windows_node.join("node_modules/npm"), "11.16.0");
        assert_eq!(
            manager_version_from_executable(&windows_node.join("npm.cmd"), GlobalManagerKind::Npm)
                .as_deref(),
            Some("11.16.0")
        );
    }

    #[test]
    fn pnpm_ten_blocks_unreviewed_builds_by_default() {
        let context = context(GlobalManagerKind::Pnpm, Some("11.28.5"), &[]);
        let package = GlobalPackageIdentity {
            install_key: "pkg".into(),
            display_name: "pkg".into(),
            version: Some("1.0.0".into()),
            resolved_identity: Some("pkg@1.0.0".into()),
            source: GlobalPackageSource::Registry,
            root: PathBuf::from("/pkg"),
        };
        match resolve_pnpm_policy(&context, &package, &ConfigSet::default()) {
            GlobalScriptPolicy::Blocked { reason, .. } => {
                assert_eq!(reason, GlobalBlockReason::BuildsNotApproved)
            }
            other => panic!("unexpected policy: {other:?}"),
        }
    }

    #[test]
    fn pnpm_nine_allows_builds_by_default() {
        let context = context(GlobalManagerKind::Pnpm, Some("9.15.9"), &[]);
        let package = GlobalPackageIdentity {
            install_key: "pkg".into(),
            display_name: "pkg".into(),
            version: Some("1.0.0".into()),
            resolved_identity: Some("pkg@1.0.0".into()),
            source: GlobalPackageSource::Registry,
            root: PathBuf::from("/pkg"),
        };
        assert!(matches!(
            resolve_pnpm_policy(&context, &package, &ConfigSet::default()),
            GlobalScriptPolicy::Allowed { .. }
        ));
    }

    #[test]
    fn pnpm_local_archives_require_the_locked_dependency_path() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("global/v11");
        let group = workspace.join("group");
        let root = group.join("node_modules/@scope/pkg");
        write_package(
            &root,
            "@scope/pkg",
            "1.0.0",
            &[("postinstall", "echo ran")],
            &[],
        );
        std::fs::write(
            group.join("pnpm-lock.yaml"),
            r#"
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      '@scope/pkg': { version: 'file:../pkg.tgz' }
packages:
  '@scope/pkg@file:../pkg.tgz':
    version: 1.0.0
    resolution: { tarball: 'file:../pkg.tgz' }
"#,
        )
        .unwrap();
        let mut context = context(GlobalManagerKind::Pnpm, Some("11.28.5"), &[]);
        context.layout = GlobalPackageLayout::PnpmHome {
            home: temp.path().to_path_buf(),
        };
        context
            .child_env
            .insert("HOME".into(), temp.path().display().to_string());
        let key = "@scope/pkg@file:../pkg.tgz";
        for (rules, approved) in [
            ("'@scope/pkg': true".to_string(), false),
            (format!("'{key}': true"), true),
            (format!("'{key}': true, '@scope/pkg': false"), false),
            (format!("'{key}': false"), false),
            ("'@scope/pkg@file:../other.tgz': true".to_string(), false),
        ] {
            std::fs::write(
                workspace.join("pnpm-workspace.yaml"),
                format!("allowBuilds: {{{rules}}}"),
            )
            .unwrap();
            let report = inspect_global_packages(&context, &GlobalPackageScope::all());
            assert_eq!(report.packages.len(), 1);
            let diagnostic = &report.packages[0];
            assert_eq!(diagnostic.package.source, GlobalPackageSource::Local);
            assert!(!diagnostic.policy.is_unknown(), "{rules}");
            assert_eq!(diagnostic.policy.is_blocked(), !approved, "{rules}");
            if !approved {
                assert!(diagnostic.remedies.iter().any(|remedy| matches!(remedy,
                    GlobalRemedy::NativePolicy { entries, reinstall: None, .. } if entries == &[key]
                )));
            }
        }
    }

    #[test]
    fn pnpm_eleven_reads_only_the_global_workspace_and_cli_build_rules() {
        let cases: &[(&str, &[&str], &str)] = &[
            ("allowBuilds: {pkg: true}", &[], "allowed"),
            ("allowBuilds: {pkg: false}", &[], "blocked"),
            (
                "allowBuilds: {pkg: false}",
                &["--allow-build=pkg"],
                "allowed",
            ),
            (
                "allowBuilds: {pkg: true}",
                &["--allow-build=!pkg"],
                "blocked",
            ),
            ("allowBuilds: {pkg: true, pkg@1.0.0: false}", &[], "blocked"),
            ("allowBuilds: {pkg: true}", &["--ignore-scripts"], "blocked"),
            (
                "allowBuilds: {pkg: true}\nignoreScripts: true",
                &["--ignore-scripts=false"],
                "allowed",
            ),
            (
                "allowBuilds: {pkg: false}",
                &["--dangerously-allow-all-builds"],
                "allowed",
            ),
            ("allowBuilds: {}", &[], "blocked"),
            ("allowBuilds: [", &[], "unknown"),
        ];
        for (yaml, args, expected) in cases {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().join("pnpm");
            let workspace = home.join("global/v11");
            let root = workspace.join("group/node_modules/pkg");
            write_package(
                &root,
                "pkg",
                "1.0.0",
                &[("postinstall", "echo ran")],
                &[("pkg", "cli.js")],
            );
            std::fs::write(root.join("cli.js"), "console.log('ready')").unwrap();
            std::fs::write(workspace.join("pnpm-workspace.yaml"), yaml).unwrap();
            // These two policies belong to the caller and XDG config, not the
            // global workspace. Neither can authorize this global package.
            std::fs::write(
                temp.path().join("pnpm-workspace.yaml"),
                "allowBuilds: {pkg: true}",
            )
            .unwrap();
            let xdg = temp.path().join("config/pnpm");
            std::fs::create_dir_all(&xdg).unwrap();
            std::fs::write(xdg.join("config.yaml"), "allowBuilds: {pkg: true}").unwrap();
            let mut context = context(GlobalManagerKind::Pnpm, Some("11.28.5"), &[]);
            context.cwd = temp.path().to_path_buf();
            context
                .child_env
                .insert("HOME".into(), temp.path().display().to_string());
            context.child_env.insert(
                "XDG_CONFIG_HOME".into(),
                temp.path().join("config").display().to_string(),
            );
            context.layout = GlobalPackageLayout::PnpmHome { home };
            context.invocation.config_args = args.iter().map(|value| value.to_string()).collect();
            let report = inspect_global_packages(&context, &GlobalPackageScope::all());
            assert_eq!(report.packages.len(), 1);
            let policy = &report.packages[0].policy;
            match *expected {
                "allowed" => assert!(
                    matches!(policy, GlobalScriptPolicy::Allowed { .. }),
                    "{yaml}: {policy:?}"
                ),
                "blocked" => assert!(policy.is_blocked(), "{yaml}: {policy:?}"),
                "unknown" => assert!(policy.is_unknown(), "{yaml}: {policy:?}"),
                _ => unreachable!(),
            }
            if args.is_empty() && *expected != "unknown" {
                let source = match policy {
                    GlobalScriptPolicy::Allowed { source }
                    | GlobalScriptPolicy::Blocked { source, .. } => source,
                    _ => unreachable!(),
                };
                assert_eq!(
                    *source,
                    GlobalPolicySource::GlobalConfig(workspace.join("pnpm-workspace.yaml"))
                );
            }
        }
    }

    #[test]
    fn pnpm_eleven_global_dir_selects_its_own_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let global = temp.path().join("selected");
        std::fs::create_dir_all(global.join("v11")).unwrap();
        std::fs::write(
            global.join("v11/pnpm-workspace.yaml"),
            "allowBuilds: {pkg: true}",
        )
        .unwrap();
        let mut context = context(GlobalManagerKind::Pnpm, Some("11.28.5"), &[]);
        context.cwd = temp.path().to_path_buf();
        context.invocation.config_args = vec!["--global-dir".into(), "selected".into()];
        let config = config_layers(&context);
        assert_eq!(
            config.pnpm_workspace.unwrap().0,
            global.join("v11/pnpm-workspace.yaml")
        );
    }

    #[cfg(unix)]
    #[test]
    fn pnpm_group_directory_aliases_do_not_duplicate_package_observations() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("pnpm");
        let global = home.join("global/v11");
        let group = global.join("group-a");
        write_package(&group.join("node_modules/pkg"), "pkg", "1.0.0", &[], &[]);
        std::os::unix::fs::symlink(&group, global.join("group-alias")).unwrap();
        write_package(
            &global.join("group-b/node_modules/pkg"),
            "pkg",
            "2.0.0",
            &[],
            &[],
        );
        let mut context = context(GlobalManagerKind::Pnpm, Some("11.28.5"), &[]);
        context.layout = GlobalPackageLayout::PnpmHome { home };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert_eq!(report.packages.len(), 2);
        assert!(report.packages.iter().any(|package| {
            package.package.version.as_deref() == Some("1.0.0")
                && package.package.root == group.join("node_modules/pkg")
        }));
        let versions: BTreeSet<_> = report
            .packages
            .iter()
            .map(|package| package.package.version.as_deref())
            .collect();
        assert_eq!(versions, BTreeSet::from([Some("1.0.0"), Some("2.0.0")]));
    }

    /// A value option such as `--cache`/`--store-dir` consumes the next argv
    /// entry whether it comes before or after the subcommand. Missing this
    /// classifies the cache path as the command and silently skips the
    /// post-install check.
    #[test]
    fn value_options_before_or_after_the_subcommand_keep_the_target() {
        let cases: &[(GlobalManagerKind, &[&str])] = &[
            (
                GlobalManagerKind::Npm,
                &["--cache", "/tmp/npm-cache", "install", "-g", "pkg"],
            ),
            (
                GlobalManagerKind::Npm,
                &["install", "--cache", "/tmp/npm-cache", "-g", "pkg"],
            ),
            (
                GlobalManagerKind::Npm,
                &["install", "-g", "--script-shell", "/bin/sh", "pkg"],
            ),
            (
                GlobalManagerKind::Pnpm,
                &["--store-dir", "/tmp/pnpm-store", "add", "-g", "pkg"],
            ),
            (
                GlobalManagerKind::Pnpm,
                &["add", "-g", "--store-dir", "/tmp/pnpm-store", "pkg"],
            ),
        ];
        for (kind, args) in cases {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let invocation = classify_invocation(*kind, &args, &BTreeMap::new());
            assert_eq!(
                invocation.kind,
                GlobalInvocationKind::Install,
                "{kind:?} {args:?}"
            );
            assert!(invocation.installs_globally(), "{kind:?} {args:?}");
            assert_eq!(invocation.packages, vec!["pkg"], "{kind:?} {args:?}");
        }
    }

    #[test]
    fn invocation_separator_keeps_operands_out_of_config() {
        for kind in [GlobalManagerKind::Npm, GlobalManagerKind::Pnpm] {
            let args = ["install", "-g", "--", "--no-global", "--cache", "pkg"].map(str::to_string);
            let invocation = classify_invocation(kind, &args, &BTreeMap::new());
            assert!(invocation.installs_globally());
            assert_eq!(invocation.packages, ["--no-global", "--cache", "pkg"]);
        }
    }

    /// An explicit `--global=false`/`--no-global` or `--dry-run=false` must win
    /// over a bare key-presence check and over the environment.
    #[test]
    fn boolean_overrides_are_read_by_value() {
        for kind in [GlobalManagerKind::Npm, GlobalManagerKind::Pnpm] {
            for (flags, global, dry_run) in [
                (vec!["-g", "--no-global"], false, false),
                (vec!["--global=false", "-g"], true, false),
                (vec!["-g", "--dry-run", "--dry-run=false"], true, false),
                (vec!["-g", "--dry-run=false", "--dry-run"], true, true),
            ] {
                let args = [vec!["install"], flags, vec!["pkg"]]
                    .concat()
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                let invocation = classify_invocation(kind, &args, &BTreeMap::new());
                assert_eq!(invocation.global, global, "{kind:?} {args:?}");
                assert_eq!(invocation.dry_run, dry_run, "{kind:?} {args:?}");
            }
        }
        let invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &[
                "install".into(),
                "-g".into(),
                "--global=false".into(),
                "pkg".into(),
            ],
            &BTreeMap::new(),
        );
        assert!(!invocation.installs_globally());

        let invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &["install".into(), "--no-global".into(), "pkg".into()],
            &BTreeMap::new(),
        );
        assert!(!invocation.installs_globally());

        let invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &[
                "install".into(),
                "-g".into(),
                "--dry-run=false".into(),
                "pkg".into(),
            ],
            &BTreeMap::new(),
        );
        assert!(invocation.installs_globally());
        assert!(!invocation.dry_run);

        // Environment names are case-insensitive; an explicit CLI false wins.
        let env = BTreeMap::from([("NPM_CONFIG_GLOBAL".to_string(), "true".to_string())]);
        let invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &["install".into(), "--global=false".into(), "pkg".into()],
            &env,
        );
        assert!(!invocation.installs_globally());
        let invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &["install".into(), "pkg".into()],
            &env,
        );
        assert!(invocation.installs_globally());
    }

    #[test]
    fn invocation_classification_ignores_version_queries() {
        let args = vec!["--version".to_string()];
        let invocation = classify_invocation(GlobalManagerKind::Npm, &args, &BTreeMap::new());
        assert_eq!(invocation.kind, GlobalInvocationKind::Other);
        assert!(!invocation.installs_globally());

        let args = vec!["install".into(), "-g".into(), "pkg@1".into()];
        let invocation = classify_invocation(GlobalManagerKind::Npm, &args, &BTreeMap::new());
        assert_eq!(invocation.kind, GlobalInvocationKind::Install);
        assert!(invocation.installs_globally());
        assert_eq!(invocation.packages, vec!["pkg@1"]);
    }

    #[test]
    fn scope_narrows_registry_specs_and_widens_unmappable_targets() {
        // Plain, versioned and scoped registry specs map to their install key.
        let args = vec![
            "install".into(),
            "-g".into(),
            "pkg@1".into(),
            "@scope/tool".into(),
        ];
        let invocation = classify_invocation(GlobalManagerKind::Npm, &args, &BTreeMap::new());
        let scope = GlobalPackageScope::from_invocation(&invocation);
        assert_eq!(
            scope.names,
            Some(BTreeSet::from([
                "@scope/tool".to_string(),
                "pkg".to_string()
            ]))
        );

        // An empty target list inspects everything.
        let invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &["update".into(), "-g".into()],
            &BTreeMap::new(),
        );
        assert!(GlobalPackageScope::from_invocation(&invocation)
            .names
            .is_none());

        // A local path or tarball cannot be mapped to an install key.
        for target in [
            "./pkg-1.0.0.tgz",
            "/tmp/pkg-1.0.0.tgz",
            "file:../pkg",
            "link:../pkg",
            "npm:alias@^1",
            "https://example.invalid/pkg.tgz",
        ] {
            let args = vec!["install".into(), "-g".into(), target.into()];
            let invocation = classify_invocation(GlobalManagerKind::Npm, &args, &BTreeMap::new());
            assert!(
                GlobalPackageScope::from_invocation(&invocation)
                    .names
                    .is_none(),
                "{target} should widen the scan"
            );
        }
    }

    #[test]
    fn record_diagnostics_dedups_unchanged_observations() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        let prefix = dirs.npm_global_prefix();
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let context = GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.path().to_path_buf(),
            child_env: BTreeMap::new(),
            layout: GlobalPackageLayout::NpmPrefix {
                prefix: prefix.clone(),
            },
        };
        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        let first = record_diagnostics(&dirs, &context, &report, true);
        assert_eq!(first.len(), 1);
        let second = record_diagnostics(&dirs, &context, &report, true);
        assert!(second.is_empty());
    }

    fn installed_context(temp: &Path, prefix: &Path, home: &Path) -> GlobalDiagnosticContext {
        GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: PathBuf::from("/tools/npm/bin/npm"),
            },
            invocation: GlobalInvocation {
                kind: GlobalInvocationKind::Install,
                global: true,
                packages: Vec::new(),
                dry_run: false,
                config_args: Vec::new(),
            },
            cwd: temp.to_path_buf(),
            child_env: BTreeMap::from([("HOME".to_string(), home.display().to_string())]),
            layout: GlobalPackageLayout::NpmPrefix {
                prefix: prefix.to_path_buf(),
            },
        }
    }

    /// A same-name update can leave the bin command and its file untouched, so
    /// the bin-directory mtime carries no evidence. The dedup key must follow
    /// the observed package content instead, otherwise the second install is
    /// silently skipped.
    #[test]
    fn same_name_update_with_unchanged_bin_is_reported_again() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        let prefix = dirs.npm_global_prefix();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        let cli = root.join("cli.js");
        let bin_modified = std::fs::metadata(&cli).unwrap().modified().unwrap();
        let context = installed_context(temp.path(), &prefix, &home);

        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert_eq!(record_diagnostics(&dirs, &context, &report, true).len(), 1);
        // Repeating the same command with no change stays quiet.
        assert!(record_diagnostics(&dirs, &context, &report, true).is_empty());

        // Same install key, same bin name, same bin bytes and mtime; only the
        // package version changed. This is what an in-place upgrade looks like.
        write_package(
            &root,
            "pkg",
            "2.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        assert_eq!(
            std::fs::metadata(&cli).unwrap().modified().unwrap(),
            bin_modified,
            "the fixture must leave the bin file untouched"
        );
        let upgraded = inspect_global_packages(&context, &GlobalPackageScope::all());
        let changed = record_diagnostics(&dirs, &context, &upgraded, true);
        assert_eq!(changed.len(), 1, "an in-place upgrade must be re-reported");
        assert_eq!(changed[0].package.version.as_deref(), Some("2.0.0"));
    }

    /// Allowing the scripts clears the recorded problem; removing the allow
    /// entry makes the same package report again.
    #[test]
    fn policy_change_clears_and_restores_the_recorded_problem() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        let prefix = dirs.npm_global_prefix();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = modules(&prefix).join("pkg");
        write_package(
            &root,
            "pkg",
            "1.0.0",
            &[("postinstall", "node install.js")],
            &[("pkg", "cli.js")],
        );
        std::fs::write(root.join("cli.js"), b"#!/usr/bin/env node\n").unwrap();
        std::fs::write(
            modules(&prefix).join(".package-lock.json"),
            r#"{"packages":{"node_modules/pkg":{"resolved":"https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz"}}}"#,
        )
        .unwrap();
        let context = installed_context(temp.path(), &prefix, &home);

        let report = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert_eq!(record_diagnostics(&dirs, &context, &report, true).len(), 1);

        let npmrc = home.join(".npmrc");
        std::fs::write(&npmrc, "allow-scripts=pkg\n").unwrap();
        let allowed = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert!(matches!(
            allowed.packages[0].policy,
            GlobalScriptPolicy::Allowed { .. }
        ));
        assert!(
            record_diagnostics(&dirs, &context, &allowed, true).is_empty(),
            "an allowed package has nothing to report"
        );
        assert!(load_diagnostic_state(&dirs).packages.is_empty());

        std::fs::remove_file(&npmrc).unwrap();
        let blocked = inspect_global_packages(&context, &GlobalPackageScope::all());
        assert_eq!(
            record_diagnostics(&dirs, &context, &blocked, true).len(),
            1,
            "the problem must be reported again after the policy regresses"
        );
    }

    #[test]
    fn state_key_is_scoped_to_manager_and_root() {
        let context = context(GlobalManagerKind::Npm, Some("12.1.0"), &[]);
        let package = GlobalPackageIdentity {
            install_key: "pkg".into(),
            display_name: "pkg".into(),
            version: Some("1.0.0".into()),
            resolved_identity: None,
            source: GlobalPackageSource::Registry,
            root: PathBuf::from("/pkg"),
        };
        assert!(state_key(&context, &package).starts_with("npm|/data/global/npm|pkg"));
    }
}
