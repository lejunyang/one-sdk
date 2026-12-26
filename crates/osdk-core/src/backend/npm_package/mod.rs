use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::backend::native_npm::{self, NativeNpmInstall, ScriptPolicy};
use crate::backend::{Backend, Ctx, InstallCtx};
use crate::config::ToolConfigOrigin;
use crate::error::{Error, Result};
use crate::inventory::{DynamicToolBin, DynamicToolManifest};
use crate::npm_tools::{
    NpmInstaller, ToolScope, LOCKED_NPM_INSTALLER_OPTION, LOCKED_NPM_NATIVE_LOCK_FORMAT_OPTION,
    LOCKED_NPM_NATIVE_LOCK_KIND_OPTION, LOCKED_NPM_NATIVE_LOCK_SHA256_OPTION,
    LOCKED_NPM_SCOPE_OPTION,
};
use crate::pipeline;
use crate::source::Source;
use crate::tool::{InstallDependency, InstallDependencyKind, InstallIdentity, InstallScope};
use crate::version::{ToolRequest, ToolVersion, VersionInfo, VersionSpec};

const PROVIDER: &str = "npm-package";
const GLOBAL_INSTALL_NAMESPACE: &str = "npm-global";
const PROJECT_DIR: &str = "project";
const NPM_DIR: &str = "npm";
const NPM_CACHE_VERSION: &str = "v1";
const NATIVE_NPMRC_SOURCE: &str = "npmrc";
const CACHE_DIR: &str = "cache";
const NPM_LOCKFILE_NAME: &str = "package-lock.json";
/// Installer recorded by isolated (synthetic-project) installs.
///
/// Project-scoped installs always drive npm through the synthetic project, so
/// the receipt records a fixed value rather than the requested installer. It is
/// matched on reuse, which means receipts written by older versions -- when this
/// was `aube` -- no longer match and are reinstalled instead of trusted.
const ISOLATED_INSTALLER: &str = "npm";
const NPM_LOCK_FORMAT: &str = "package-lock-v3";
const PROJECT_NPM_BIN_ROOT: &str = ".osdk/npm-bin";
const PROJECT_NPM_BIN_GENERATIONS: &str = "generations";
const PROJECT_NPM_BIN_CURRENT: &str = "current";
const PROJECT_NPM_BIN_MANIFEST: &str = "manifest.json";
const PROJECT_NPM_BIN_BIN_DIR: &str = "bin";
const PROJECT_NPM_BIN_SCHEMA: u32 = 1;
const PROJECT_NPM_BIN_MAX_JSON_BYTES: u64 = 1024 * 1024;
const PROJECT_NPM_LOCKFILE: &str = "osdk.lock";
const PROJECT_NPM_LOCK_MAX_BYTES: u64 = 16 * 1024 * 1024;
const PROJECT_NPM_LAUNCHER_MAX_BYTES: u64 = 256 * 1024;
const NPM_INSTALL_RECEIPT_FILE: &str = ".osdk-npm-receipt.json";
const NPM_INSTALL_RECEIPT_SCHEMA: u32 = 1;
const NPM_INSTALL_RECEIPT_MAX_BYTES: u64 = 64 * 1024;
const NPM_PACKAGE_MANIFEST_MAX_BYTES: u64 = 1024 * 1024;
const NPM_NATIVE_LOCK_MAX_BYTES: u64 = 16 * 1024 * 1024;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
const OSDK_PROJECT_NPM_CMD_MARKER: &str = ":: osdk-project-npm-bin v1";
static NEXT_PROJECT_NPM_BIN_TEMPORARY: AtomicU64 = AtomicU64::new(0);

pub const LOCKED_NPM_PACKAGE_OPTION: &str = "__osdk_npm_package";
pub const LOCKED_NPM_LOCK_FORMAT_OPTION: &str = "__osdk_npm_lock_format";
pub const LOCKED_NPM_LOCK_SHA256_OPTION: &str = "__osdk_npm_lock_sha256";
pub const LOCKED_NPM_LOCKFILE_OPTION: &str = "__osdk_npm_lockfile";
pub const LOCKED_NPM_NODE_VERSION_OPTION: &str = "__osdk_node_version";

/// One resolved project npm selection recorded in the curated bin manifest.
/// `configured_spec` comes from the already-trusted project configuration;
/// `version` is the exact installed package version that was validated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectNpmBinSelection {
    pub backend: String,
    pub configured_spec: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectNpmBinManifest {
    schema: u32,
    generation: String,
    platform: String,
    selections: Vec<ProjectNpmBinSelection>,
    bins: Vec<ProjectNpmBinManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectNpmBinManifestEntry {
    name: String,
    backend: String,
    target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectNpmBinCurrent {
    schema: u32,
    generation: String,
}

#[derive(Debug, Deserialize)]
struct ProjectNpmLockfile {
    schema: u32,
    #[serde(default)]
    platforms: BTreeMap<String, ProjectNpmPlatformLock>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectNpmPlatformLock {
    #[serde(default)]
    tools: BTreeMap<String, ProjectNpmLockedTool>,
}

#[derive(Debug, Deserialize)]
struct ProjectNpmLockedTool {
    request: String,
    version: String,
    #[serde(default)]
    npm: Option<ProjectNpmLockedMetadata>,
}

#[derive(Debug, Deserialize)]
struct ProjectNpmLockedMetadata {
    package: String,
    scope: String,
}

#[derive(Debug)]
struct ValidatedProjectNpmBin {
    name: String,
    project_relative_target: PathBuf,
}

pub struct NpmPackageBackend {
    id: String,
    package: String,
}

#[derive(Debug)]
pub(crate) struct LockedNpmGraph<'a> {
    lockfile: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NpmGraphIdentity {
    sha256: String,
    root_integrity: String,
    root_source: String,
    root_tarball: Option<String>,
}

/// Backend-specific evidence observed after an npm install. None of these
/// fields select the physical install root unless the corresponding digest was
/// already present in the request and therefore included in `InstallIdentity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NpmInstallReceipt {
    pub schema: u32,
    pub provider: String,
    pub package: String,
    pub installer: String,
    pub node_version: String,
    pub build_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_integrity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_lock_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_lock_sha256: Option<String>,
}

struct UnlockedNpmResolution {
    sources: Vec<Source>,
    root_checksum: pipeline::Checksum,
    root_urls: Vec<String>,
}

pub fn npm_receipt_path(install_root: &Path) -> PathBuf {
    install_root.join(NPM_INSTALL_RECEIPT_FILE)
}

fn write_npm_receipt(install_root: &Path, receipt: &NpmInstallReceipt) -> Result<()> {
    let path = npm_receipt_path(install_root);
    let bytes = serde_json::to_vec_pretty(receipt)?;
    std::fs::write(&path, bytes).map_err(|error| Error::io(path, error))
}

pub fn load_npm_receipt(install_root: &Path) -> Result<NpmInstallReceipt> {
    let path = npm_receipt_path(install_root);
    let bytes = crate::inventory::read_stable_regular_file(&path, NPM_INSTALL_RECEIPT_MAX_BYTES)
        .map_err(|error| Error::io(&path, error))?;
    let receipt: NpmInstallReceipt = serde_json::from_slice(&bytes)?;
    if receipt.schema != NPM_INSTALL_RECEIPT_SCHEMA {
        return Err(Error::config(format!(
            "unsupported npm install receipt schema `{}`",
            receipt.schema
        )));
    }
    Ok(receipt)
}

/// Minimal view of npm's `package-lock.json`.
///
/// npm keys `packages` by install path (`""` for the root project,
/// `node_modules/<name>` for a dependency) and stores `integrity`/`resolved`
/// directly on the entry. This differs from pnpm-style v9 locks, which nest the
/// same data under `packages["<name>@<version>"].resolution` and additionally
/// carry an `importers` table -- so the two formats are not interchangeable and
/// each needs its own reader.
#[derive(Debug, Deserialize)]
struct IdentityLockfile {
    #[serde(rename = "lockfileVersion")]
    lockfile_version: u32,
    packages: BTreeMap<String, IdentityPackage>,
}

#[derive(Debug, Deserialize)]
struct IdentityPackage {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    integrity: Option<String>,
    #[serde(default)]
    resolved: Option<String>,
}

impl NpmPackageBackend {
    #[cfg(feature = "install")]
    pub async fn resolve_delegated_version(
        &self,
        ctx: &Ctx,
        req: &ToolRequest,
    ) -> Result<ToolVersion> {
        self.resolve_with_sources(ctx, req, true).await
    }

    #[cfg(feature = "install")]
    async fn resolve_with_sources(
        &self,
        ctx: &Ctx,
        req: &ToolRequest,
        delegated: bool,
    ) -> Result<ToolVersion> {
        crate::backend::dynamic::validate_options(self.id(), &req.options)?;
        let sources = if delegated {
            // Native project and global delegates decide their own registry policy.
            let sources = crate::source::select::effective_sources(ctx, self);
            crate::source::select::ranked_source_candidates(ctx, self, sources).await?
        } else {
            crate::source::select::ranked_source_list(ctx, self).await?
        };
        let mut version = self.registry_result(
            &sources,
            crate::npm::resolve_package_version(ctx, &sources, &self.package, self.id(), req).await,
        )?;
        let scope = self
            .selected_scope(ctx, &version)?
            .unwrap_or(ToolScope::Project);
        if !delegated && scope == ToolScope::Project {
            if let Some(source) = ctx
                .config
                .tool_sources(self.id())
                .and_then(|cfg| cfg.pin.as_deref())
                .and_then(|pin| sources.iter().find(|source| source.id == pin))
            {
                version.options.insert(
                    "__osdk_npm_registry".into(),
                    source.download_url.trim_end_matches('/').into(),
                );
            }
        }
        if let Some(node_version) = selected_node_version_for(ctx, scope) {
            version
                .options
                .entry(LOCKED_NPM_NODE_VERSION_OPTION.into())
                .or_insert(node_version);
        }
        Ok(version)
    }

    fn registry_result<T>(&self, sources: &[Source], result: Result<T>) -> Result<T> {
        result.map_err(|error| {
            if sources.iter().any(|source| {
                source.kind == crate::source::SourceKind::Mirror && source.id == NATIVE_NPMRC_SOURCE
            }) {
                Error::other(format!(
                    "{}: anonymous npmrc registry access failed: {error}. \
                     Add an anonymous custom registry in `[sources]` and select it with `--source`",
                    self.id
                ))
            } else {
                error
            }
        })
    }

    pub fn from_id(id: &str) -> Option<Self> {
        let id = crate::inventory::canonical_dynamic_id(id).ok()?;
        let package = id.strip_prefix("npm:")?.to_string();
        Some(Self { id, package })
    }

    /// Complete identity for an osdk-owned npm install. Project-managed npm
    /// packages deliberately never call this path or write this manifest.
    pub fn install_identity(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        scope: ToolScope,
    ) -> Result<InstallIdentity> {
        let node_version = tv
            .options
            .get(LOCKED_NPM_NODE_VERSION_OPTION)
            .cloned()
            .or_else(|| selected_node_version_for(ctx, scope))
            .ok_or_else(|| Error::other(crate::t!("err.npm_dynamic_managed_node_required")))?;
        let dependencies = vec![InstallDependency {
            kind: InstallDependencyKind::Runtime,
            id: "node".into(),
            version: node_version,
            identity: None,
        }];
        let mut materials = BTreeMap::new();
        if scope == ToolScope::Project {
            let registry = tv.options.get("__osdk_npm_registry").cloned().or_else(|| {
                let pin = ctx.config.tool_sources(self.id())?.pin.as_deref()?;
                crate::source::select::effective_sources(ctx, self)
                    .into_iter()
                    .find(|source| source.id == pin)
                    .map(|source| source.download_url.trim_end_matches('/').to_string())
            });
            if let Some(registry) = registry {
                materials.insert("registry".into(), registry);
            }
        }
        if let Some(digest) = tv.options.get(LOCKED_NPM_LOCK_SHA256_OPTION) {
            materials.insert("lock-graph-sha256".into(), digest.to_ascii_lowercase());
        }
        // Compact schema-3 native-lock metadata can be reconstructed from an
        // install after publication, so it is verification evidence rather than
        // a locator input. Including it would make the install root change after
        // the first successful install. The receipt binds the digest back to the
        // observed native lock on every reuse/selection path. The legacy frozen
        // graph digest is different: it exists only as a pre-install replay input.
        InstallIdentity::new(
            self.id(),
            &tv.version,
            ctx.platform.to_string(),
            match scope {
                ToolScope::Project => InstallScope::Isolated,
                ToolScope::Global => InstallScope::Global,
            },
            &tv.options,
            dependencies,
            materials,
        )
    }

    pub fn install_locator(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        scope: ToolScope,
    ) -> Result<crate::dirs::InstallLocator> {
        crate::dirs::InstallLocator::new(&ctx.dirs, self.install_identity(ctx, tv, scope)?)
    }

    pub fn isolated_install_root_for(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<PathBuf> {
        Ok(self
            .install_locator(ctx, tv, ToolScope::Project)?
            .install_root()
            .to_path_buf())
    }

    pub fn global_install_root_for(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<PathBuf> {
        Ok(self
            .install_locator(ctx, tv, ToolScope::Global)?
            .install_root()
            .to_path_buf())
    }

    /// Version-only npm roots are legacy detection locations. They never
    /// authorize reuse or execution.
    pub fn legacy_isolated_install_root(&self, ctx: &Ctx, version: &str) -> PathBuf {
        ctx.dirs.install_path(self.id(), version)
    }

    pub fn legacy_global_install_root_path(&self, ctx: &Ctx, version: &str) -> PathBuf {
        ctx.dirs.install_path(
            &format!("{GLOBAL_INSTALL_NAMESPACE}:{}", self.package),
            version,
        )
    }

    pub fn project_dir_for(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<PathBuf> {
        Ok(self.isolated_install_root_for(ctx, tv)?.join(PROJECT_DIR))
    }

    pub fn global_project_dir_for(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<PathBuf> {
        Ok(self.global_install_root_for(ctx, tv)?.join(PROJECT_DIR))
    }

    /// Resolve the install root that should serve the current selection. An
    /// explicit lock scope wins, followed by config provenance. With no scope
    /// signal, the compatibility isolated install wins and global is a
    /// fallback. This avoids deriving scope from a deduplicated version list.
    pub fn selected_install_root(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Option<PathBuf>> {
        let scope = self.selected_scope(ctx, tv)?.unwrap_or(ToolScope::Project);
        let root = match scope {
            ToolScope::Project => self.isolated_install_root_for(ctx, tv)?,
            ToolScope::Global => self.global_install_root_for(ctx, tv)?,
        };
        self.validate_completed_install(ctx, tv, scope, &root)
            .map(|available| available.then_some(root))
    }

    /// Resolve a path for `osdk where` using an already-resolved selection.
    /// Explicit scope metadata on `tv` wins over config provenance; without
    /// either signal, this preserves the historical isolated-first fallback.
    pub fn where_install_root_for(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Option<PathBuf>> {
        self.selected_install_root(ctx, tv)
    }

    /// List complete versions available to the scope selected by explicit
    /// `ToolVersion` metadata or config provenance. This prevents callers
    /// from resolving a range against the union of project and global roots.
    pub fn list_installed_for(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        Ok(self
            .list_installed_identities_for(ctx, tv)?
            .into_iter()
            .map(|candidate| candidate.version)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    /// Return complete installed npm selections without collapsing distinct
    /// runtime/material identities that happen to share the same package
    /// version. Lifecycle callers must retain the selected `ToolVersion` so a
    /// later active Node change cannot redirect `where` or `uninstall`.
    pub fn list_installed_identities_for(
        &self,
        ctx: &Ctx,
        selector: &ToolVersion,
    ) -> Result<Vec<ToolVersion>> {
        match self.selected_scope(ctx, selector)? {
            Some(ToolScope::Project) => {
                self.complete_identities_under(ctx, selector, ToolScope::Project)
            }
            Some(ToolScope::Global) => {
                self.complete_identities_under(ctx, selector, ToolScope::Global)
            }
            None => {
                let mut candidates =
                    self.complete_identities_under(ctx, selector, ToolScope::Project)?;
                candidates.extend(self.complete_identities_under(
                    ctx,
                    selector,
                    ToolScope::Global,
                )?);
                candidates.sort_by(|left, right| {
                    (&left.version, &left.options).cmp(&(&right.version, &right.options))
                });
                candidates.dedup();
                Ok(candidates)
            }
        }
    }

    /// A plain uninstall can name an isolated version without selecting its
    /// material options. Keep all validated identities so ambiguity is visible.
    pub fn isolated_uninstall_candidates(
        &self,
        ctx: &Ctx,
        selector: Option<&ToolVersion>,
        spec: &VersionSpec,
    ) -> Result<Vec<ToolVersion>> {
        // Check only the requested versions. A broken receipt or old frozen
        // graph on an unrelated version must not block this removal.
        self.matching_identities(ctx, selector, ToolScope::Project, |version| match spec {
            VersionSpec::Exact(want) | VersionSpec::Pinned(want) => version == want,
            VersionSpec::Prefix(_) => spec.matches_version(version),
            _ => false,
        })
    }

    /// Explicitly scope an installed-version query without fabricating lock
    /// metadata. Primarily useful for commands such as `where --global`.
    pub fn list_installed_for_scope(&self, ctx: &Ctx, scope: ToolScope) -> Result<Vec<String>> {
        self.list_manifest_versions(ctx, Some(scope))
    }

    /// Compatibility query for callers that only have an exact version. It
    /// intentionally has no explicit scope signal, but can still recover one
    /// from config provenance. New callers should retain a `ToolVersion` and
    /// use [`Self::where_install_root_for`].
    pub fn where_install_root(&self, ctx: &Ctx, version: &str) -> Result<Option<PathBuf>> {
        let mut tv = ToolVersion::new(self.id(), version);
        if let Some(request) = crate::shim::dynamic_request_from_config(ctx, self.id()) {
            tv.options = request.options;
        }
        self.where_install_root_for(ctx, &tv)
    }

    /// Locate a global install, including the pre-isolation layout where a
    /// global manifest occupied the compatibility isolated root.
    pub fn existing_global_install_root(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
    ) -> Result<Option<PathBuf>> {
        let global = self.global_install_root_for(ctx, tv)?;
        if global.join(".osdk-complete").is_file()
            && self.validate_completed_install(ctx, tv, ToolScope::Global, &global)?
        {
            return Ok(Some(global));
        }
        Ok(None)
    }

    /// Locate a complete pre-isolation global install occupying the legacy
    /// isolated root. Callers can use this as a compatibility source while
    /// reinstalling into the canonical global root. The directory must not be
    /// renamed directly because installs from earlier versions may contain absolute bin
    /// symlinks rooted at the old location.
    pub fn legacy_global_install_root(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
    ) -> Result<Option<PathBuf>> {
        let _ = (ctx, tv);
        Ok(None)
    }

    /// Remove only a pre-isolation global root after a replacement global
    /// install has been fully published. Isolated installs are never eligible.
    pub fn remove_legacy_global_install(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<bool> {
        let _ = (ctx, tv);
        Ok(false)
    }

    /// Remove one global npm install without touching the isolated sibling.
    /// The legacy location is eligible only when its manifest explicitly says
    /// `scope = global`.
    pub fn uninstall_global(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<bool> {
        let canonical = self.global_install_root_for(ctx, tv)?;
        let root = if canonical.join(".osdk-complete").is_file()
            && self.validate_completed_install(ctx, tv, ToolScope::Global, &canonical)?
        {
            Some(canonical)
        } else {
            self.legacy_global_install_root(ctx, tv)?
        };
        let Some(root) = root else {
            return Ok(false);
        };
        let _ = crate::inventory::remove_manifest(&root);
        std::fs::remove_dir_all(&root).map_err(|error| Error::io(&root, error))?;
        Ok(true)
    }

    fn selected_scope(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Option<ToolScope>> {
        if let Some(scope) = tv.options.get(LOCKED_NPM_SCOPE_OPTION) {
            return scope.parse().map(Some);
        }
        let mut matched_project = false;
        let mut matched_global = false;
        for (key, value) in &ctx.config.tools {
            let matches = key == self.id()
                || ToolRequest::parse(value).is_ok_and(|request| request.backend == self.id);
            if !matches {
                continue;
            }
            match ctx.config.tool_origins.get(key) {
                Some(ToolConfigOrigin::ProjectConfig(_) | ToolConfigOrigin::ToolVersions(_)) => {
                    matched_project = true;
                }
                Some(ToolConfigOrigin::GlobalConfig(_)) => matched_global = true,
                None if ctx.config.global_tool_configs.contains_key(key) => matched_global = true,
                None => {}
            }
        }
        Ok(if matched_project {
            Some(ToolScope::Project)
        } else if matched_global {
            Some(ToolScope::Global)
        } else {
            None
        })
    }

    /// Validate a complete npm install before reuse, selection, recovery, or
    /// execution. The identity-addressed path is necessary but not sufficient:
    /// the receipt, package graph/native lock, published bins, and exact Node
    /// runtime dependency must all still agree with the manifest.
    pub fn validate_completed_install(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        scope: ToolScope,
        root: &Path,
    ) -> Result<bool> {
        if !is_regular_file(&root.join(".osdk-complete")) {
            return Ok(false);
        }
        let Some(manifest) = self.manifest_at(ctx, root, tv)? else {
            return Ok(false);
        };
        let expected_scope = match scope {
            ToolScope::Project => InstallScope::Isolated,
            ToolScope::Global => InstallScope::Global,
        };
        if manifest.identity.scope != expected_scope
            || !manifest.matches_identity(&self.install_identity(ctx, tv, scope)?)
        {
            return Ok(false);
        }
        let Some(node_version) = exact_node_dependency(&manifest.identity) else {
            return Ok(false);
        };
        if !managed_node_is_runnable(ctx, node_version)? {
            return Ok(false);
        }
        let receipt = match load_npm_receipt(root) {
            Ok(receipt) => receipt,
            Err(_) => return Ok(false),
        };
        if !receipt_matches_identity(self, tv, scope, &manifest.identity, &receipt)?
            || !manifest_bins_are_confined(root, &manifest)?
        {
            return Ok(false);
        }
        match scope {
            ToolScope::Project => {
                // Inventory retains the schema-2 graph digest in the install
                // identity, without the original sidecar. A replay request
                // carrying any payload metadata must still validate it in full.
                if [
                    LOCKED_NPM_PACKAGE_OPTION,
                    LOCKED_NPM_LOCK_FORMAT_OPTION,
                    LOCKED_NPM_LOCKFILE_OPTION,
                ]
                .iter()
                .any(|key| tv.options.contains_key(*key))
                {
                    self.locked_graph(tv)?;
                }
                validate_isolated_install_evidence(
                    root,
                    &self.package,
                    &tv.version,
                    &Self::build_policy(tv)?,
                    &receipt,
                    manifest
                        .identity
                        .materials
                        .get("lock-graph-sha256")
                        .map(String::as_str),
                )
            }
            ToolScope::Global => {
                validate_global_install_evidence(root, &self.package, &tv.version, &receipt)
            }
        }
    }

    fn complete_identities_under(
        &self,
        ctx: &Ctx,
        selector: &ToolVersion,
        scope: ToolScope,
    ) -> Result<Vec<ToolVersion>> {
        self.matching_identities(ctx, Some(selector), scope, |_| true)
    }

    fn matching_identities(
        &self,
        ctx: &Ctx,
        selector: Option<&ToolVersion>,
        scope: ToolScope,
        matches_version: impl Fn(&str) -> bool,
    ) -> Result<Vec<ToolVersion>> {
        let base = match scope {
            ToolScope::Project => ctx
                .dirs
                .installs
                .join(crate::dirs::sanitize_tool_id(self.id())),
            ToolScope::Global => ctx
                .dirs
                .installs
                .join(crate::dirs::sanitize_tool_id(&format!(
                    "{GLOBAL_INSTALL_NAMESPACE}:{}",
                    self.package
                ))),
        };
        let mut candidates = Vec::new();
        if !base.exists() {
            return Ok(candidates);
        }
        let report = crate::inventory::scan_installs(
            &ctx.dirs.installs,
            &crate::inventory::ScanOptions::default(),
        )?;
        let expected_options = selector
            .map(|tv| crate::backend::dynamic::identity_options(self.id(), &tv.options))
            .transpose()?;
        for install in report.installs {
            if !install.install_root.starts_with(&base)
                || install.manifest.identity.tool != self.id
                || install.manifest.identity.platform != ctx.platform.to_string()
                || !matches_version(&install.manifest.identity.version)
                || expected_options
                    .as_ref()
                    .is_some_and(|options| &install.manifest.identity.material_options != options)
                || install.manifest.identity.scope
                    != match scope {
                        ToolScope::Project => InstallScope::Isolated,
                        ToolScope::Global => InstallScope::Global,
                    }
            {
                continue;
            }
            let mut candidate = if let Some(selector) =
                selector.filter(|tv| tv.options.contains_key(LOCKED_NPM_NODE_VERSION_OPTION))
            {
                selector.clone()
            } else {
                let Some(candidate) = inventory_validation_candidate(&install.manifest) else {
                    continue;
                };
                candidate
            };
            candidate.version = install.manifest.identity.version.clone();
            if let (ToolScope::Project, Some(registry)) =
                (scope, install.manifest.identity.materials.get("registry"))
            {
                candidate
                    .options
                    .insert("__osdk_npm_registry".into(), registry.clone());
            }
            candidate
                .options
                .insert(LOCKED_NPM_SCOPE_OPTION.into(), scope.as_str().into());
            if self.validate_completed_install(ctx, &candidate, scope, &install.install_root)? {
                candidates.push(candidate);
            }
        }
        candidates.sort_by(|left, right| {
            (&left.version, &left.options).cmp(&(&right.version, &right.options))
        });
        candidates.dedup();
        Ok(candidates)
    }

    fn list_manifest_versions(&self, ctx: &Ctx, scope: Option<ToolScope>) -> Result<Vec<String>> {
        let report = crate::inventory::scan_installs(
            &ctx.dirs.installs,
            &crate::inventory::ScanOptions::default(),
        )?;
        let expected_scope = scope.map(|scope| match scope {
            ToolScope::Project => InstallScope::Isolated,
            ToolScope::Global => InstallScope::Global,
        });
        let mut versions = BTreeSet::new();
        for install in report.installs {
            if install.manifest.identity.tool != self.id
                || install.manifest.identity.platform != ctx.platform.to_string()
                || !expected_scope.is_none_or(|scope| install.manifest.identity.scope == scope)
            {
                continue;
            }
            let scope = match install.manifest.identity.scope {
                InstallScope::Isolated => ToolScope::Project,
                InstallScope::Global => ToolScope::Global,
                InstallScope::ProjectManaged => continue,
            };
            let Some(candidate) = inventory_validation_candidate(&install.manifest) else {
                continue;
            };
            if self.validate_completed_install(ctx, &candidate, scope, &install.install_root)? {
                versions.insert(candidate.version);
            }
        }
        let mut versions: Vec<String> = versions.into_iter().collect();
        crate::version::sort_installed_versions(&mut versions);
        Ok(versions)
    }

    pub fn package(&self) -> &str {
        &self.package
    }

    /// Validate that this exact package owns at least one runnable bin in a
    /// user project. This checks package.json#bin and then validates the
    /// corresponding launcher target instead of accepting an unrelated entry
    /// that merely happens to exist in node_modules/.bin.
    pub fn validate_project_package_bins(
        &self,
        project_dir: &Path,
        expected_version: &str,
    ) -> Result<Vec<String>> {
        Ok(self
            .validated_project_package_bins(project_dir, expected_version)?
            .into_iter()
            .map(|bin| bin.name)
            .collect())
    }

    fn validated_project_package_bins(
        &self,
        project_dir: &Path,
        expected_version: &str,
    ) -> Result<Vec<ValidatedProjectNpmBin>> {
        let package_dir = package_install_dir(project_dir, &self.package);
        let manifest_path = package_dir.join("package.json");
        let bytes = crate::inventory::read_stable_regular_file(
            &manifest_path,
            NPM_PACKAGE_MANIFEST_MAX_BYTES,
        )
        .map_err(|error| Error::io(&manifest_path, error))?;
        let manifest: serde_json::Value = serde_json::from_slice(&bytes)?;
        if manifest.get("name").and_then(serde_json::Value::as_str) != Some(&self.package)
            || manifest.get("version").and_then(serde_json::Value::as_str) != Some(expected_version)
        {
            return Err(Error::other(format!(
                "installed project package identity mismatch: expected {}@{}",
                self.package, expected_version
            )));
        }
        let entries = package_bin_entries(&manifest, &self.package)?;
        let bin_dir = project_dir.join("node_modules/.bin");
        let canonical_project =
            dunce::canonicalize(project_dir).map_err(|error| Error::io(project_dir, error))?;
        let canonical_package =
            dunce::canonicalize(&package_dir).map_err(|error| Error::io(&package_dir, error))?;
        if !canonical_package.starts_with(&canonical_project) {
            return Err(Error::other(format!(
                "installed npm package {} resolves outside project {}",
                self.package,
                canonical_project.display()
            )));
        }
        let mut validated = Vec::with_capacity(entries.len());
        for (name, relative_target) in &entries {
            if relative_target.is_absolute()
                || relative_target.as_os_str().is_empty()
                || relative_target.components().any(|component| {
                    matches!(
                        component,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
            {
                return Err(Error::other(format!(
                    "npm package {} declares unsafe bin path {}",
                    self.package,
                    relative_target.display()
                )));
            }
            let declared_path = package_dir.join(relative_target);
            let declared_target = dunce::canonicalize(&declared_path)
                .map_err(|error| Error::io(&declared_path, error))?;
            if !declared_target.is_file() || !declared_target.starts_with(&canonical_package) {
                return Err(Error::other(crate::t!(
                    "err.npm_bin_outside_install_root",
                    name = name,
                    path = canonical_package.display()
                )));
            }
            let launcher = global_bin_entry(&bin_dir, name).ok_or_else(|| {
                Error::other(crate::t!(
                    "err.npm_bin_target_unresolved",
                    name = name,
                    path = bin_dir.display()
                ))
            })?;
            #[cfg(not(windows))]
            validate_unix_project_launcher(&launcher, name, &self.package, &declared_target)?;
            #[cfg(windows)]
            validate_windows_project_launcher(
                &bin_dir,
                &launcher,
                name,
                &self.package,
                &declared_target,
            )?;
            let project_relative_target = declared_target
                .strip_prefix(&canonical_project)
                .map_err(|_| {
                    Error::other(format!(
                        "npm package {} bin `{name}` resolves outside project {}",
                        self.package,
                        canonical_project.display()
                    ))
                })?
                .to_path_buf();
            validated.push(ValidatedProjectNpmBin {
                name: name.clone(),
                project_relative_target,
            });
        }
        Ok(validated)
    }

    pub fn npm_cache_dir(ctx: &Ctx) -> PathBuf {
        ctx.dirs
            .cache
            .join(NPM_DIR)
            .join(NPM_CACHE_VERSION)
            .join(CACHE_DIR)
    }

    pub fn npm_store_dir(ctx: &Ctx) -> PathBuf {
        ctx.dirs.store.join(NPM_DIR)
    }

    fn build_policy(tv: &ToolVersion) -> Result<BuildPolicy> {
        let Some(raw) = tv.options.get("allow_builds") else {
            return Ok(BuildPolicy::Deny);
        };
        let raw = raw.trim();
        if raw.is_empty()
            || matches!(
                raw.to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off"
            )
        {
            return Ok(BuildPolicy::Deny);
        }
        if matches!(
            raw.to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        ) {
            return Ok(BuildPolicy::AllowAll);
        }
        let mut packages = raw
            .split(',')
            .map(str::trim)
            .filter(|package| !package.is_empty())
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>();
        if packages.is_empty()
            || packages
                .iter()
                .any(|package| validate_npm_package_name(package).is_none())
        {
            return Err(Error::config(crate::t!("err.npm_allow_builds_invalid")));
        }
        packages.sort();
        packages.dedup();
        Ok(BuildPolicy::Packages(packages))
    }

    pub fn write_empty_project_manifest(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        Self::write_project_manifest(
            &self.project_dir_for(ctx, tv)?,
            None,
            &Self::build_policy(tv)?,
        )
    }

    fn write_project_manifest(
        project_dir: &Path,
        dependency: Option<(&str, &str)>,
        build_policy: &BuildPolicy,
    ) -> Result<()> {
        std::fs::create_dir_all(project_dir).map_err(|error| Error::io(project_dir, error))?;
        let mut manifest = serde_json::json!({
            "name": "osdk-dynamic-npm-tool",
            "private": true
        });
        if let Some((package, version)) = dependency {
            manifest["dependencies"] = serde_json::Value::Object(
                [(
                    package.to_string(),
                    serde_json::Value::String(version.to_string()),
                )]
                .into_iter()
                .collect(),
            );
        }
        // A per-package build allowlist is recorded under a private key rather
        // than acted on: npm has no equivalent of pnpm's `onlyBuiltDependencies`
        // and only offers all-or-nothing `--ignore-scripts`. `script_policy`
        // therefore treats `Packages` as Deny, and this key exists so the
        // recorded intent stays visible and verifiable in the manifest.
        if let BuildPolicy::Packages(packages) = build_policy {
            let allow_builds = packages
                .iter()
                .map(|package| (package.clone(), serde_json::Value::Bool(true)))
                .collect::<serde_json::Map<_, _>>();
            manifest["osdk"] = serde_json::json!({ "allowBuilds": allow_builds });
        }
        let package_json = project_dir.join("package.json");
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        std::fs::write(&package_json, bytes).map_err(|error| Error::io(&package_json, error))
    }

    fn locked_graph<'a>(&self, tv: &'a ToolVersion) -> Result<Option<LockedNpmGraph<'a>>> {
        let values = [
            tv.options.get(LOCKED_NPM_PACKAGE_OPTION),
            tv.options.get(LOCKED_NPM_LOCK_FORMAT_OPTION),
            tv.options.get(LOCKED_NPM_LOCK_SHA256_OPTION),
            tv.options.get(LOCKED_NPM_LOCKFILE_OPTION),
        ];
        // Schema 3 intentionally carries package/installer/scope metadata
        // without the old frozen graph payload. Package identity alone must
        // therefore not opt into the legacy graph reader.
        if values[1..].iter().all(|value| value.is_none()) {
            return Ok(None);
        }

        let required = |key, value: Option<&'a String>| {
            value.map(String::as_str).ok_or_else(|| {
                Error::other(crate::t!("err.npm_lock_graph_option_missing", key = key))
            })
        };
        let package = required(LOCKED_NPM_PACKAGE_OPTION, values[0])?;
        let format = required(LOCKED_NPM_LOCK_FORMAT_OPTION, values[1])?;
        let sha256 = required(LOCKED_NPM_LOCK_SHA256_OPTION, values[2])?;
        let lockfile = required(LOCKED_NPM_LOCKFILE_OPTION, values[3])?;

        if tv.backend != self.id || package != self.package {
            return Err(Error::other(crate::t!(
                "err.npm_lock_graph_identity_mismatch",
                expected_tool = self.id,
                expected_package = self.package,
                actual_tool = tv.backend,
                actual_package = package
            )));
        }
        if format != NPM_LOCK_FORMAT {
            return Err(Error::other(crate::t!(
                "err.npm_lock_graph_format_unsupported",
                format = format,
                tool = self.id,
                expected = NPM_LOCK_FORMAT
            )));
        }
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Error::other(crate::t!(
                "err.npm_lock_graph_digest_invalid",
                tool = self.id
            )));
        }
        let actual = pipeline::verify::hash_bytes(lockfile.as_bytes(), pipeline::HashAlgo::Sha256);
        if actual != sha256 {
            return Err(Error::ChecksumMismatch {
                name: crate::t!("label.npm_lock_graph", tool = self.id),
                expected: sha256.to_string(),
                actual,
            });
        }

        Ok(Some(LockedNpmGraph { lockfile }))
    }

    fn validate_compact_lock_metadata(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        // Scope alone is also used as an in-process routing hint by explicit
        // compatibility commands; it is not compact lock metadata.
        let metadata_present = tv.options.contains_key(LOCKED_NPM_PACKAGE_OPTION)
            || tv
                .options
                .contains_key(crate::npm_tools::LOCKED_NPM_INSTALLER_OPTION)
            || tv
                .options
                .contains_key(crate::npm_tools::LOCKED_NPM_NATIVE_LOCK_KIND_OPTION)
            || tv
                .options
                .contains_key(crate::npm_tools::LOCKED_NPM_NATIVE_LOCK_FORMAT_OPTION)
            || tv
                .options
                .contains_key(crate::npm_tools::LOCKED_NPM_NATIVE_LOCK_SHA256_OPTION);
        if !metadata_present || tv.options.contains_key(LOCKED_NPM_LOCKFILE_OPTION) {
            return Ok(());
        }
        let package = tv
            .options
            .get(LOCKED_NPM_PACKAGE_OPTION)
            .ok_or_else(|| Error::other("compact npm lock metadata is missing package identity"))?;
        if package != &self.package {
            return Err(Error::other(format!(
                "compact npm lock package mismatch: expected {}, found {package}",
                self.package
            )));
        }
        let scope = tv.options.get(crate::npm_tools::LOCKED_NPM_SCOPE_OPTION);
        let installer = tv
            .options
            .get(crate::npm_tools::LOCKED_NPM_INSTALLER_OPTION)
            .ok_or_else(|| Error::other("compact npm lock metadata is missing installer"))?;
        let root = match scope.map(String::as_str) {
            Some("global") => self
                .existing_global_install_root(ctx, tv)?
                .unwrap_or(self.global_install_root_for(ctx, tv)?),
            Some("project") => return Ok(()),
            _ => return Err(Error::other("compact npm lock metadata has invalid scope")),
        };
        let manifest = DynamicToolManifest::load(&root)?;
        let receipt = load_npm_receipt(&root)?;
        if manifest.identity.scope != InstallScope::Global || receipt.installer != *installer {
            return Err(Error::other(format!(
                "global npm install metadata does not match the lock for {}@{}",
                self.id, tv.version
            )));
        }
        let keys = [
            crate::npm_tools::LOCKED_NPM_NATIVE_LOCK_KIND_OPTION,
            crate::npm_tools::LOCKED_NPM_NATIVE_LOCK_FORMAT_OPTION,
            crate::npm_tools::LOCKED_NPM_NATIVE_LOCK_SHA256_OPTION,
        ];
        let present = keys
            .iter()
            .map(|key| tv.options.get(*key))
            .collect::<Vec<_>>();
        if present.iter().all(|value| value.is_none()) {
            return Ok(());
        }
        if present.iter().any(|value| value.is_none()) {
            return Err(Error::other(
                "compact npm native-lock metadata is incomplete",
            ));
        }
        let expected_format = present[1].expect("validated above");
        let expected_digest = present[2].expect("validated above");
        if receipt.native_lock_format.as_ref() != Some(expected_format)
            || receipt.native_lock_sha256.as_ref() != Some(expected_digest)
        {
            return Err(Error::other(format!(
                "global npm native lock metadata does not match the lock for {}@{}",
                self.id, tv.version
            )));
        }
        Ok(())
    }

    fn restore_locked_project(
        &self,
        project_dir: &Path,
        tv: &ToolVersion,
        build_policy: &BuildPolicy,
        graph: &LockedNpmGraph<'_>,
    ) -> Result<()> {
        Self::write_project_manifest(
            project_dir,
            Some((&self.package, &tv.version)),
            build_policy,
        )?;
        let lockfile_path = project_dir.join(NPM_LOCKFILE_NAME);
        std::fs::write(&lockfile_path, graph.lockfile.as_bytes())
            .map_err(|error| Error::io(lockfile_path, error))
    }

    pub async fn prepare_lock_graph(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<PathBuf> {
        if tv.backend != self.id {
            return Err(Error::other(crate::t!(
                "err.npm_lock_graph_tool_mismatch",
                expected = self.id,
                actual = tv.backend
            )));
        }
        let lock_path = ctx.dirs.lock_dir(self.id()).join(format!(
            "{}.lock",
            crate::dirs::sanitize_version_component(&tv.version)
        ));
        let _lock = crate::lock::FileLock::acquire(lock_path)?;
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let project_dir = self.project_dir_for(ctx, tv)?;
        let build_policy = Self::build_policy(tv)?;
        let node_bin_dir = managed_node(ctx, tv)?.0;
        let lockfile_path = project_dir.join(NPM_LOCKFILE_NAME);
        let mut last_error = None;
        for (index, source) in sources.iter().enumerate() {
            // `--package-lock-only --ignore-scripts` has no package lifecycle
            // side effects, so it is safe to rebuild this synthetic input and
            // retry another registry. A stale lock from the previous attempt
            // must never be mistaken for success.
            let _ = std::fs::remove_file(&lockfile_path);
            Self::write_project_manifest(
                &project_dir,
                Some((&self.package, &tv.version)),
                &build_policy,
            )?;
            Self::write_project_npmrc(&project_dir, Some(&source.download_url))?;
            let result = native_npm::resolve_lock_only(&NativeNpmInstall {
                project_dir: &project_dir,
                node_bin_dir: &node_bin_dir,
                cache_dir: Self::npm_cache_dir(ctx),
                registry: Some(source.download_url.clone()),
                scripts: ScriptPolicy::Deny,
                offline: ctx.config.settings.offline,
            });
            match result {
                Ok(()) if lockfile_path.is_file() => return Ok(lockfile_path),
                Ok(()) => {
                    last_error = Some(Error::other(crate::t!(
                        "err.npm_lock_graph_not_produced",
                        package = self.package,
                        version = tv.version
                    )));
                }
                Err(error) => last_error = Some(error),
            }
            tracing::warn!(
                source = %source.id,
                attempt = index + 1,
                total = sources.len(),
                "{}",
                crate::i18n::trf(
                    "log.download_failover",
                    &[("err", &last_error.as_ref().expect("set above").to_string())]
                )
            );
        }
        let _ = std::fs::remove_file(&lockfile_path);
        let error = last_error.unwrap_or_else(|| Error::NoUsableSource {
            tool: self.id().to_string(),
            tried: sources.len(),
        });
        self.registry_result(&sources, Err(error))
    }

    fn write_project_npmrc(project_dir: &Path, url: Option<&str>) -> Result<()> {
        let npmrc = project_dir.join(".npmrc");
        if let Some(url) = url {
            let contents = format!("registry={url}\n");
            std::fs::write(&npmrc, contents).map_err(|error| Error::io(&npmrc, error))?;
        } else if npmrc.exists() {
            std::fs::remove_file(&npmrc).map_err(|error| Error::io(&npmrc, error))?;
        }
        Ok(())
    }

    fn validate_install_layout(project_dir: &Path, package: &str) -> Result<PathBuf> {
        let package_dir = package_install_dir(project_dir, package);
        if !package_dir.is_dir() {
            return Err(Error::other(crate::t!(
                "err.npm_install_package_missing",
                package = package,
                path = project_dir.display()
            )));
        }
        let bin_dir = project_dir.join("node_modules").join(".bin");
        if !bin_dir.is_dir() {
            return Err(Error::other(crate::t!(
                "err.npm_install_bin_dir_missing",
                package = package
            )));
        }
        Ok(bin_dir)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_manifest(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        install_root: &Path,
        bin_dir: &Path,
        node_version: &str,
        build_policy: &BuildPolicy,
        graph_identity: &NpmGraphIdentity,
    ) -> Result<DynamicToolManifest> {
        let identity = self.install_identity(ctx, tv, ToolScope::Project)?;
        let mut manifest = DynamicToolManifest::from_identity(identity)?;
        manifest.bins = discover_bins(install_root, bin_dir)?;
        write_npm_receipt(
            install_root,
            &NpmInstallReceipt {
                schema: NPM_INSTALL_RECEIPT_SCHEMA,
                provider: PROVIDER.into(),
                package: self.package.clone(),
                installer: ISOLATED_INSTALLER.into(),
                node_version: node_version.into(),
                build_policy: build_policy.identity(),
                graph_sha256: Some(graph_identity.sha256.clone()),
                root_integrity: Some(graph_identity.root_integrity.clone()),
                root_source: Some(graph_identity.root_source.clone()),
                native_lock_format: None,
                native_lock_sha256: None,
            },
        )?;
        manifest.normalize()
    }

    /// Validate a synthetic-project install produced by an explicitly managed
    /// npm-compatible installer and publish the common dynamic inventory.
    ///
    /// The caller owns the package-manager invocation and its native lock. The
    /// confined bin-target validation is applied here rather than in the caller,
    /// so no installer can publish launcher paths outside the osdk install root.
    pub fn finalize_global_install(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        bin_dir: &Path,
        node_version: &str,
        installer: &str,
        native_lock: Option<(&str, &str)>,
    ) -> Result<DynamicToolManifest> {
        let install_root = self.global_install_root_for(ctx, tv)?;
        self.finalize_global_install_at(
            ctx,
            tv,
            &install_root,
            bin_dir,
            node_version,
            installer,
            native_lock,
        )
    }

    /// Validate and finalize a global install assembled in an arbitrary root.
    /// This lets callers publish through a staging directory: package/bin
    /// validation, inventory creation, and the completion marker all happen
    /// before the staging directory is swapped into its final path.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_global_install_at(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        install_root: &Path,
        bin_dir: &Path,
        node_version: &str,
        installer: &str,
        native_lock: Option<(&str, &str)>,
    ) -> Result<DynamicToolManifest> {
        let package_dir = if installer == "npm" {
            #[cfg(windows)]
            let modules = install_root.join("node_modules");
            #[cfg(not(windows))]
            let modules = install_root.join("lib/node_modules");
            modules.join(&self.package)
        } else {
            install_root.to_path_buf()
        };
        if !package_dir.is_dir() {
            return Err(Error::other(crate::t!(
                "err.npm_install_package_missing",
                package = self.package,
                path = install_root.display()
            )));
        }
        let identity = self.install_identity(ctx, tv, ToolScope::Global)?;
        let mut manifest = DynamicToolManifest::from_identity(identity)?;
        manifest.bins = discover_global_bins(install_root, bin_dir)?;
        write_npm_receipt(
            install_root,
            &NpmInstallReceipt {
                schema: NPM_INSTALL_RECEIPT_SCHEMA,
                provider: PROVIDER.into(),
                package: self.package.clone(),
                installer: installer.into(),
                node_version: node_version.into(),
                build_policy: Self::build_policy(tv)?.identity(),
                graph_sha256: None,
                root_integrity: None,
                root_source: None,
                native_lock_format: native_lock.map(|value| value.0.to_string()),
                native_lock_sha256: native_lock.map(|value| value.1.to_string()),
            },
        )?;
        let manifest = manifest.normalize()?;
        manifest.write_atomic(install_root)?;
        crate::store::manifest::Manifest::record_tree(install_root, self.id(), &tv.version)?;
        std::fs::write(install_root.join(".osdk-complete"), b"")
            .map_err(|error| Error::io(install_root.join(".osdk-complete"), error))?;
        Ok(manifest)
    }

    fn manifest_at(
        &self,
        ctx: &Ctx,
        install_root: &Path,
        tv: &ToolVersion,
    ) -> Result<Option<DynamicToolManifest>> {
        let path = DynamicToolManifest::manifest_path(install_root);
        if !path.is_file() {
            return Ok(None);
        }
        let manifest = DynamicToolManifest::load(install_root)?;
        let scope = match manifest.identity.scope {
            InstallScope::Isolated => ToolScope::Project,
            InstallScope::Global => ToolScope::Global,
            InstallScope::ProjectManaged => return Ok(None),
        };
        if !manifest.matches_identity(&self.install_identity(ctx, tv, scope)?) {
            return Err(Error::other(format!(
                "npm inventory identity mismatch at {}",
                path.display()
            )));
        }
        Ok(Some(manifest))
    }
}

#[async_trait]
impl Backend for NpmPackageBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn default_sources(&self) -> Vec<Source> {
        crate::backend::npm_cli::NpmBackend.default_sources()
    }

    fn probe_url(&self, ctx: &Ctx, source: &Source) -> Option<String> {
        crate::backend::npm_cli::NpmBackend.probe_url(ctx, source)
    }

    #[cfg(feature = "install")]
    fn restrict_sources(&self, ctx: &Ctx, sources: Vec<Source>) -> Result<Vec<Source>> {
        // A synthetic install records the pinned registry in its identity.
        if let Some(source) = ctx
            .config
            .tool_sources(self.id())
            .and_then(|cfg| cfg.pin.as_deref())
            .and_then(|pin| sources.iter().find(|source| source.id == pin))
        {
            return Ok(vec![source.clone()]);
        }
        // Like the global preflight, resolve user configuration outside the
        // invoking project. The synthetic project's own npmrc is written later.
        let cwd = ctx.dirs.data.join("npm-registry-preflight");
        match crate::package_registry::isolated_native_npm_registry(ctx, &cwd) {
            Ok(Some(url)) => Ok(vec![Source::mirror(NATIVE_NPMRC_SOURCE, &url, 0)]),
            Ok(None) => Ok(sources),
            Err(error) => Err(Error::config(format!(
                "{}: cannot use native npm configuration in an isolated install ({error}). \
                 Add an anonymous custom registry in `[sources]` and select it with `--source`",
                self.id
            ))),
        }
    }

    #[cfg(feature = "install")]
    fn install_matches_source(
        &self,
        _ctx: &Ctx,
        _tv: &ToolVersion,
        root: &Path,
        identity: &InstallIdentity,
        source: &Source,
    ) -> Result<bool> {
        if let Some(registry) = identity.materials.get("registry") {
            return Ok(registry == source.download_url.trim_end_matches('/'));
        }
        // Old installs retain the synthetic installer's exact registry setting.
        let Ok(npmrc) = std::fs::read_to_string(root.join(PROJECT_DIR).join(".npmrc")) else {
            return Ok(false);
        };
        Ok(npmrc
            .lines()
            .find_map(|line| line.strip_prefix("registry="))
            .is_some_and(|registry| {
                registry.trim_end_matches('/') == source.download_url.trim_end_matches('/')
            }))
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let versions = self.registry_result(
            &sources,
            crate::npm::list_versions(ctx, &sources, &self.package).await,
        )?;
        Ok(versions
            .into_iter()
            .map(|version| VersionInfo {
                stable: !version.contains('-'),
                version,
                lts: None,
            })
            .collect())
    }

    #[cfg(feature = "install")]
    async fn resolve_version(&self, ctx: &Ctx, req: &ToolRequest) -> Result<ToolVersion> {
        let delegated = req
            .options
            .get(LOCKED_NPM_SCOPE_OPTION)
            .is_some_and(|scope| scope == ToolScope::Global.as_str());
        self.resolve_with_sources(ctx, req, delegated).await
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ictx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let ctx = ictx.ctx;
        self.validate_compact_lock_metadata(ctx, tv)?;
        let locator = self.install_locator(ctx, tv, ToolScope::Project)?;
        let install_root = locator.install_root().to_path_buf();
        let project_dir = install_root.join(PROJECT_DIR);
        let locked_graph = self.locked_graph(tv)?;
        let build_policy = Self::build_policy(tv)?;
        if ctx.config.settings.offline
            && locked_graph.is_none()
            && !install_root.join(".osdk-complete").is_file()
        {
            return Err(Error::other(crate::t!(
                "err.npm_offline_lock_graph_required",
                tool = self.id,
                version = tv.version
            )));
        }
        let (node_bin_dir, node_version) = managed_node(ctx, tv)?;
        if install_matches(
            &install_root,
            locator.identity(),
            &self.package,
            locked_graph.as_ref(),
            &build_policy,
        )? {
            return Ok(());
        }
        let _lock = crate::lock::FileLock::acquire(locator.lock_path())?;
        if install_matches(
            &install_root,
            locator.identity(),
            &self.package,
            locked_graph.as_ref(),
            &build_policy,
        )? {
            return Ok(());
        }
        if ctx.config.settings.offline && locked_graph.is_none() {
            return Err(Error::other(crate::t!(
                "err.npm_offline_lock_graph_required",
                tool = self.id,
                version = tv.version
            )));
        }
        let unlocked_resolution = if locked_graph.is_none() {
            let sources = crate::source::select::ranked_source_list(ctx, self).await?;
            let dist = self.registry_result(
                &sources,
                crate::npm::resolve_dist(ctx, &sources, &self.package, &tv.version).await,
            )?;
            let root_checksum = dist.checksum.ok_or_else(|| {
                Error::other(crate::t!(
                    "err.npm_package_sri_missing",
                    package = self.package,
                    version = tv.version
                ))
            })?;
            Some(UnlockedNpmResolution {
                sources,
                root_checksum,
                root_urls: dist.urls,
            })
        } else {
            None
        };
        if install_root.exists() {
            let _ = std::fs::remove_dir_all(&install_root);
        }
        std::fs::create_dir_all(&install_root).map_err(|error| Error::io(&install_root, error))?;

        if let Some(graph) = locked_graph.as_ref() {
            self.restore_locked_project(&project_dir, tv, &build_policy, graph)?;
            Self::write_project_npmrc(&project_dir, None)?;
            let request = NativeNpmInstall {
                project_dir: &project_dir,
                node_bin_dir: &node_bin_dir,
                cache_dir: Self::npm_cache_dir(ctx),
                registry: None,
                scripts: script_policy(&build_policy),
                offline: ctx.config.settings.offline,
            };
            if let Err(error) = native_npm::install_frozen(&request) {
                let _ = std::fs::remove_dir_all(&install_root);
                return Err(error);
            }
        } else {
            let resolution = unlocked_resolution
                .as_ref()
                .expect("unlocked npm resolution is prepared before mutating the install root");
            let mut last_error = None;
            for source in &resolution.sources {
                if install_root.exists() {
                    let _ = std::fs::remove_dir_all(&install_root);
                }
                std::fs::create_dir_all(&install_root)
                    .map_err(|error| Error::io(&install_root, error))?;
                Self::write_project_manifest(
                    &project_dir,
                    Some((&self.package, &tv.version)),
                    &build_policy,
                )?;
                Self::write_project_npmrc(&project_dir, Some(&source.download_url))?;
                let request = NativeNpmInstall {
                    project_dir: &project_dir,
                    node_bin_dir: &node_bin_dir,
                    cache_dir: Self::npm_cache_dir(ctx),
                    registry: Some(source.download_url.clone()),
                    scripts: script_policy(&build_policy),
                    offline: false,
                };
                match native_npm::install(&request) {
                    Ok(()) => {
                        last_error = None;
                        break;
                    }
                    Err(error) => {
                        last_error = Some(error);
                    }
                }
            }
            if let Some(error) = last_error {
                let _ = std::fs::remove_dir_all(&install_root);
                return self.registry_result(&resolution.sources, Err(error));
            }
        }

        let bin_dir = match Self::validate_install_layout(&project_dir, &self.package) {
            Ok(bin_dir) => bin_dir,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&install_root);
                return Err(error);
            }
        };
        let graph_identity = match npm_graph_identity(&project_dir, &self.package, &tv.version) {
            Ok(identity) => identity,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&install_root);
                return Err(error);
            }
        };
        if let Some(graph) = locked_graph.as_ref() {
            let expected =
                pipeline::verify::hash_bytes(graph.lockfile.as_bytes(), pipeline::HashAlgo::Sha256);
            if graph_identity.sha256 != expected {
                let _ = std::fs::remove_dir_all(&install_root);
                return Err(Error::ChecksumMismatch {
                    name: crate::t!("label.npm_lock_graph", tool = self.id),
                    expected,
                    actual: graph_identity.sha256,
                });
            }
        } else if let Some(resolution) = unlocked_resolution.as_ref() {
            if let Err(error) = validate_unlocked_graph_identity(
                &graph_identity,
                &resolution.root_checksum,
                &resolution.root_urls,
                &self.package,
                &tv.version,
            ) {
                let _ = std::fs::remove_dir_all(&install_root);
                return Err(error);
            }
        }
        let manifest = match self.build_manifest(
            ctx,
            tv,
            &install_root,
            &bin_dir,
            &node_version,
            &build_policy,
            &graph_identity,
        ) {
            Ok(manifest) => manifest,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&install_root);
                return Err(error);
            }
        };
        manifest.write_atomic(&install_root)?;
        crate::store::manifest::Manifest::record_tree(&install_root, self.id(), &tv.version)?;
        std::fs::write(install_root.join(".osdk-complete"), b"")
            .map_err(|error| Error::io(install_root.join(".osdk-complete"), error))?;
        Ok(())
    }

    #[cfg(feature = "install")]
    async fn uninstall(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        let install_root = self.isolated_install_root_for(ctx, tv)?;
        if !install_root.exists() {
            return Ok(());
        }
        let _ = crate::inventory::remove_manifest(&install_root);
        std::fs::remove_dir_all(&install_root).map_err(|error| Error::io(&install_root, error))
    }

    fn list_installed(&self, ctx: &Ctx) -> Result<Vec<String>> {
        self.list_manifest_versions(ctx, None)
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        let Some(install_root) = self.selected_install_root(ctx, tv)? else {
            return Ok(Vec::new());
        };
        if let Some(manifest) = self.manifest_at(ctx, &install_root, tv)? {
            return Ok(manifest
                .bins
                .iter()
                .filter_map(|bin| install_root.join(&bin.path).parent().map(Path::to_path_buf))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect());
        }
        Ok(vec![install_root
            .join(PROJECT_DIR)
            .join("node_modules/.bin")])
    }

    fn exec_env(&self, ctx: &Ctx, _tv: &ToolVersion) -> Result<BTreeMap<String, String>> {
        let force = ctx.config.settings.effective_override_env(self.id());
        let mut env = crate::cache::manager_exec_env(
            &ctx.dirs.cache,
            &[
                ("npm_config_cache", "npm"),
                ("npm_config_store_dir", "npm-store"),
            ],
            force,
        );
        env.insert(
            "npm_config_cache".into(),
            Self::npm_cache_dir(ctx).display().to_string(),
        );
        env.insert(
            "npm_config_store_dir".into(),
            Self::npm_store_dir(ctx).display().to_string(),
        );
        Ok(env)
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        if let Some(install_root) = self.selected_install_root(ctx, tv)? {
            if let Some(manifest) = self.manifest_at(ctx, &install_root, tv)? {
                return Ok(manifest.bins.into_iter().map(|bin| bin.name).collect());
            }
        }
        let paths = self.bin_paths(ctx, tv)?;
        let mut names = Vec::new();
        for path in paths {
            names.extend(discover_bin_names(&path)?);
        }
        names.sort();
        names.dedup();
        if names.is_empty() {
            return Err(Error::other(crate::t!(
                "err.npm_dynamic_no_validated_executables",
                tool = self.id()
            )));
        }
        Ok(names)
    }

    fn dynamic_install_identity(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
    ) -> Result<Option<InstallIdentity>> {
        let scope = self.selected_scope(ctx, tv)?.unwrap_or(ToolScope::Project);
        self.install_identity(ctx, tv, scope).map(Some)
    }

    fn validate_dynamic_install(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        install_root: &Path,
        identity: &InstallIdentity,
    ) -> Result<bool> {
        let Some(node_version) = exact_node_dependency(identity) else {
            return Ok(false);
        };
        if !managed_node_is_runnable(ctx, node_version)? {
            return Err(Error::other(crate::t!(
                "err.shim_managed_node_required",
                tool = self.id()
            )));
        }
        let scope = match identity.scope {
            InstallScope::Isolated => ToolScope::Project,
            InstallScope::Global => ToolScope::Global,
            InstallScope::ProjectManaged => return Ok(false),
        };
        self.validate_completed_install(ctx, tv, scope, install_root)
    }
}

fn validate_npm_package_name(package: &str) -> Option<()> {
    if let Some(rest) = package.strip_prefix('@') {
        let (scope, name) = rest.split_once('/')?;
        if !valid_npm_segment(scope) || !valid_npm_segment(name) || name.contains('/') {
            return None;
        }
        return Some(());
    }
    if !valid_npm_segment(package) {
        return None;
    }
    Some(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BuildPolicy {
    Deny,
    Packages(Vec<String>),
    AllowAll,
}

impl BuildPolicy {
    fn identity(&self) -> String {
        match self {
            Self::Deny => "deny".into(),
            Self::AllowAll => "allow-all".into(),
            Self::Packages(packages) => format!("packages:{}", packages.join(",")),
        }
    }
}

mod installed;
mod project_bin;
pub use installed::*;
mod validate;
// Re-export with pub use (not pub(crate)): each item keeps its own
// visibility, so pub fns like publish_project_bin_generation /
// validated_project_bin_dir stay reachable across crates (osdk-cli, activate)
// exactly as before the split, while pub(crate) helpers stay crate-internal.
pub use project_bin::*;
pub(crate) use validate::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_manifest_records_the_requested_root_dependency() {
        let temporary = tempfile::tempdir().unwrap();
        NpmPackageBackend::write_project_manifest(
            temporary.path(),
            Some(("cowsay", "1.6.0")),
            &BuildPolicy::Deny,
        )
        .unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(temporary.path().join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["dependencies"]["cowsay"], "1.6.0");
    }

    #[test]
    fn parses_scoped_and_unscoped_names() {
        let unscoped = NpmPackageBackend::from_id("npm:Prettier").unwrap();
        assert_eq!(unscoped.id, "npm:prettier");
        assert_eq!(unscoped.package, "prettier");
        let scoped = NpmPackageBackend::from_id("npm:@Antfu/Ni").unwrap();
        assert_eq!(scoped.id, "npm:@antfu/ni");
        assert_eq!(scoped.package, "@antfu/ni");
        assert!(NpmPackageBackend::from_id("npm:@antfu").is_none());
        assert!(NpmPackageBackend::from_id("npm:@antfu/ni/extra").is_none());
        for invalid in [
            "npm:foo#bar",
            "npm:foo?bar",
            "npm:foo%2fbar",
            "npm:foo bar",
            "npm:foo\\bar",
            "npm:.",
            "npm:..",
            "npm:CON",
            "npm:@scope/AUX",
        ] {
            assert!(NpmPackageBackend::from_id(invalid).is_none(), "{invalid}");
        }
        assert!(NpmPackageBackend::from_id(&format!("npm:{}", "a".repeat(215))).is_none());
    }

    #[cfg(unix)]
    fn write_project_package_fixture(
        project: &Path,
        package: &str,
        version: &str,
        bin_name: &str,
    ) -> PathBuf {
        let package_dir = package_install_dir(project, package);
        let target = package_dir.join("bin/tool.js");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
        std::fs::write(&target, b"#!/usr/bin/env node\n").unwrap();
        std::fs::write(
            package_dir.join("package.json"),
            serde_json::to_vec(&serde_json::json!({
                "name": package,
                "version": version,
                "bin": { bin_name: "bin/tool.js" }
            }))
            .unwrap(),
        )
        .unwrap();
        target
    }

    #[test]
    fn osdk_windows_project_wrapper_round_trips_exact_target() {
        let target = "..\\..\\..\\node_modules\\prettier\\bin\\prettier.cjs";
        let wrapper = render_osdk_project_cmd_wrapper(target).unwrap();

        assert_eq!(
            wrapper,
            format!("@echo off\r\n{OSDK_PROJECT_NPM_CMD_MARKER}\r\nnode \"%~dp0{target}\" %*\r\n")
        );
        assert_eq!(parse_osdk_project_cmd_wrapper(&wrapper), Some(target));
    }

    #[test]
    fn osdk_windows_project_wrapper_rejects_appended_commands() {
        let target = "..\\pkg\\cli.js";
        let wrapper = render_osdk_project_cmd_wrapper(target).unwrap();

        assert!(parse_osdk_project_cmd_wrapper(&format!("{wrapper}calc.exe\r\n")).is_none());
        assert!(
            parse_osdk_project_cmd_wrapper(&wrapper.replace(" %*", " %* & calc.exe")).is_none()
        );
        assert!(render_osdk_project_cmd_wrapper("..\\pkg\\cli.js&calc.exe").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn project_package_bins_accept_exact_symlink_and_reject_opaque_regular_file() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path();
        let target = write_project_package_fixture(project, "prettier", "3.6.2", "prettier");
        let launcher = project.join("node_modules/.bin/prettier");
        symlink(&target, &launcher).unwrap();
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        assert_eq!(
            backend
                .validate_project_package_bins(project, "3.6.2")
                .unwrap(),
            vec!["prettier"]
        );

        std::fs::remove_file(&launcher).unwrap();
        std::fs::write(&launcher, b"#!/bin/sh\necho not-the-target\n").unwrap();
        assert!(backend
            .validate_project_package_bins(project, "3.6.2")
            .is_err());

        std::fs::write(
            &launcher,
            format!("#!/bin/sh\nexec node \"{}\" \"$@\"\n", target.display()),
        )
        .unwrap();
        assert_eq!(
            backend
                .validate_project_package_bins(project, "3.6.2")
                .unwrap(),
            vec!["prettier"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn curated_project_bin_generation_is_persistent_and_rejects_extra_files() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path();
        let target = write_project_package_fixture(project, "prettier", "3.6.2", "prettier");
        symlink(&target, project.join("node_modules/.bin/prettier")).unwrap();
        let selection = ProjectNpmBinSelection {
            backend: "npm:prettier".into(),
            configured_spec: "^3.6".into(),
            version: "3.6.2".into(),
        };
        let configured =
            BTreeMap::from([(selection.backend.clone(), selection.configured_spec.clone())]);
        let bin = publish_project_bin_generation(project, &selection, &configured).unwrap();
        assert_eq!(
            validated_project_bin_dir(project, &configured).unwrap(),
            Some(bin.clone())
        );

        let configured_with_unpublished = BTreeMap::from([
            (selection.backend.clone(), selection.configured_spec.clone()),
            ("npm:legacy".into(), "1".into()),
        ]);
        assert_eq!(
            validated_project_bin_dir(project, &configured_with_unpublished).unwrap(),
            Some(bin.clone())
        );

        std::fs::write(bin.join("unexpected"), b"payload").unwrap();
        assert!(validated_project_bin_dir(project, &configured).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn curated_project_bin_generation_rejects_symlinked_owned_root() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let project = temporary.path();
        let target = write_project_package_fixture(project, "prettier", "3.6.2", "prettier");
        symlink(&target, project.join("node_modules/.bin/prettier")).unwrap();
        symlink(outside.path(), project.join(".osdk")).unwrap();
        let selection = ProjectNpmBinSelection {
            backend: "npm:prettier".into(),
            configured_spec: "3.6.2".into(),
            version: "3.6.2".into(),
        };
        let configured =
            BTreeMap::from([(selection.backend.clone(), selection.configured_spec.clone())]);

        assert!(publish_project_bin_generation(project, &selection, &configured).is_err());
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn curated_project_selection_enforces_npm_version_constraints() {
        for (spec, exact) in [
            ("3.6.2", "3.6.2"),
            ("v3.6.2", "3.6.2"),
            ("3", "3.6.2"),
            ("3.6", "3.6.2"),
            ("^3.6.0", "3.9.1"),
            ("~3.6.0", "3.6.9"),
            (">=3.6.0 <4", "3.8.0"),
            ("^2 || ^3.6", "3.7.0"),
        ] {
            assert_eq!(
                npm_spec_satisfaction(spec, exact),
                Some(true),
                "{spec} -> {exact}"
            );
        }

        for (spec, exact) in [
            ("3.6.2", "3.6.3"),
            ("3.6", "3.7.0"),
            ("^3.6.0", "4.0.0"),
            ("~3.6.0", "3.7.0"),
            (">=3.6.0 <4", "4.0.0"),
            ("^3.6.0", "not-exact"),
        ] {
            assert_eq!(
                npm_spec_satisfaction(spec, exact),
                Some(false),
                "{spec} -> {exact}"
            );
        }
        for channel in ["latest", "beta", "next-1"] {
            assert_eq!(npm_spec_satisfaction(channel, "3.6.2"), None);
        }
        assert_eq!(npm_spec_satisfaction("workspace:*", "3.6.2"), None);
        assert_eq!(npm_spec_satisfaction("not a range", "3.6.2"), None);
    }

    #[test]
    fn curated_project_channel_requires_matching_project_lock() {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path();
        let selection = ProjectNpmBinSelection {
            backend: "npm:prettier".into(),
            configured_spec: "latest".into(),
            version: "3.6.2".into(),
        };
        let configured =
            BTreeMap::from([(selection.backend.clone(), selection.configured_spec.clone())]);
        assert!(
            validate_project_npm_selection_for_project(&selection, &configured, project).is_err()
        );

        std::fs::write(
            project.join(PROJECT_NPM_LOCKFILE),
            r#"
schema = 3

[platforms.linux-x64.tools."npm:prettier"]
request = "latest"
version = "3.6.2"

[platforms.linux-x64.tools."npm:prettier".npm]
package = "prettier"
installer = "npm"
scope = "project"
"#,
        )
        .unwrap();
        validate_project_npm_selection_for_project(&selection, &configured, project).unwrap();

        let mismatched = ProjectNpmBinSelection {
            version: "3.6.3".into(),
            ..selection
        };
        assert!(
            validate_project_npm_selection_for_project(&mismatched, &configured, project).is_err()
        );
    }

    #[test]
    fn npm_storage_is_shared_across_packages_versions_and_scopes() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let cases = [
            ("npm:prettier", "3.6.2"),
            ("npm:prettier", "3.6.1"),
            ("npm:@antfu/ni", "0.21.12"),
        ];
        let paths = cases.map(|(id, version)| {
            let backend = NpmPackageBackend::from_id(id).unwrap();
            let env = backend
                .exec_env(&ctx, &ToolVersion::new(id, version))
                .unwrap();
            (
                PathBuf::from(&env["npm_config_cache"]),
                PathBuf::from(&env["npm_config_store_dir"]),
            )
        });

        assert!(paths.iter().all(|path| path == &paths[0]));
        assert_eq!(paths[0].0, temporary.path().join("cache/npm/v1/cache"));
        assert_eq!(paths[0].1, temporary.path().join("store/npm"));
    }

    #[test]
    fn isolated_and_global_install_roots_are_distinct_for_the_same_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:@antfu/ni").unwrap();
        let version = npm_test_version(&backend, "1.0.0");
        let isolated = backend
            .install_locator(&ctx, &version, ToolScope::Project)
            .unwrap();
        let global = backend
            .install_locator(&ctx, &version, ToolScope::Global)
            .unwrap();

        assert_ne!(isolated.install_root(), global.install_root());
        assert_eq!(
            isolated.install_root(),
            backend
                .legacy_isolated_install_root(&ctx, &version.version)
                .join(crate::dirs::install_id_component(&isolated.identity().install_id).unwrap())
        );
        assert_eq!(
            global.install_root(),
            backend
                .legacy_global_install_root_path(&ctx, &version.version)
                .join(crate::dirs::install_id_component(&global.identity().install_id).unwrap())
        );
        assert_eq!(isolated.identity().scope, InstallScope::Isolated);
        assert_eq!(global.identity().scope, InstallScope::Global);
    }

    const TEST_NODE_VERSION: &str = "20.10.0";

    fn npm_test_version(backend: &NpmPackageBackend, version: &str) -> ToolVersion {
        npm_test_version_with_node(backend, version, TEST_NODE_VERSION)
    }

    fn npm_test_version_with_node(
        backend: &NpmPackageBackend,
        version: &str,
        node_version: &str,
    ) -> ToolVersion {
        let mut tool = ToolVersion::new(backend.id(), version);
        tool.options
            .insert(LOCKED_NPM_NODE_VERSION_OPTION.into(), node_version.into());
        tool
    }

    fn with_scope(mut version: ToolVersion, scope: ToolScope) -> ToolVersion {
        version
            .options
            .insert(LOCKED_NPM_SCOPE_OPTION.into(), scope.as_str().into());
        version
    }

    fn write_scope_fixture(
        backend: &NpmPackageBackend,
        ctx: &Ctx,
        version: &ToolVersion,
        scope: ToolScope,
        bin_name: &str,
    ) -> PathBuf {
        let locator = backend.install_locator(ctx, version, scope).unwrap();
        let root = locator.install_root().to_path_buf();
        let relative_bin = match scope {
            ToolScope::Project => format!("project/node_modules/.bin/{bin_name}"),
            ToolScope::Global => format!("bin/{bin_name}"),
        };
        let bin = root.join(&relative_bin);
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if scope == ToolScope::Project {
            let project = root.join(PROJECT_DIR);
            NpmPackageBackend::write_project_manifest(
                &project,
                Some((backend.package(), &version.version)),
                &NpmPackageBackend::build_policy(version).unwrap(),
            )
            .unwrap();
            std::fs::create_dir_all(package_install_dir(&project, backend.package())).unwrap();
            let lockfile = npm_test_lockfile(
                backend.package(),
                &version.version,
                "sha512-fixture-integrity",
            );
            std::fs::write(project.join(NPM_LOCKFILE_NAME), &lockfile).unwrap();
        } else {
            // A global npm install materializes into the prefix's own
            // node_modules, not into a synthetic project, and records no lock.
            #[cfg(windows)]
            let modules = root.join("node_modules");
            #[cfg(not(windows))]
            let modules = root.join("lib/node_modules");
            let package = modules.join(backend.package());
            std::fs::create_dir_all(&package).unwrap();
            std::fs::write(
                package.join("package.json"),
                serde_json::to_vec(&serde_json::json!({
                    "name": backend.package(),
                    "version": version.version,
                }))
                .unwrap(),
            )
            .unwrap();
        }
        write_node_fixture(ctx, &version.options[LOCKED_NPM_NODE_VERSION_OPTION]);
        let mut manifest = DynamicToolManifest::from_identity(locator.identity().clone()).unwrap();
        manifest.bins = vec![DynamicToolBin {
            name: bin_name.into(),
            path: relative_bin,
            ..Default::default()
        }];
        manifest.write_atomic(&root).unwrap();
        write_npm_receipt(
            &root,
            &NpmInstallReceipt {
                schema: NPM_INSTALL_RECEIPT_SCHEMA,
                provider: PROVIDER.into(),
                package: backend.package().into(),
                installer: "npm".into(),
                node_version: version.options[LOCKED_NPM_NODE_VERSION_OPTION].clone(),
                build_policy: NpmPackageBackend::build_policy(version).unwrap().identity(),
                graph_sha256: (scope == ToolScope::Project).then(|| {
                    pipeline::verify::hash_file(
                        &root.join(PROJECT_DIR).join(NPM_LOCKFILE_NAME),
                        pipeline::HashAlgo::Sha256,
                    )
                    .unwrap()
                }),
                root_integrity: (scope == ToolScope::Project)
                    .then(|| "sha512-fixture-integrity".into()),
                // The fixture lock carries `resolved`, so the derived root source
                // is that tarball URL rather than the canonical `npm:` spec.
                root_source: (scope == ToolScope::Project).then(|| {
                    format!(
                        "https://registry.example.test/{}/-/tool-{}.tgz",
                        backend.package(),
                        version.version
                    )
                }),
                // `npm install --global` writes no lockfile, so a global receipt
                // carries no native-lock evidence.
                native_lock_format: None,
                native_lock_sha256: None,
            },
        )
        .unwrap();
        std::fs::write(root.join(".osdk-complete"), b"").unwrap();
        root
    }

    fn write_node_fixture(ctx: &Ctx, version: &str) -> PathBuf {
        let root = ctx.dirs.install_path("node", version);
        let bin = if cfg!(windows) {
            root.join(node_executable_name())
        } else {
            root.join("bin").join(node_executable_name())
        };
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"node fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(root.join(".osdk-complete"), b"").unwrap();
        bin
    }

    #[test]
    fn completed_selection_rejects_marker_symlink_tampered_receipt_and_missing_node() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let root = write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "prettier");

        assert_eq!(
            backend.selected_install_root(&ctx, &version).unwrap(),
            Some(root.clone())
        );

        let marker = root.join(".osdk-complete");
        std::fs::remove_file(&marker).unwrap();
        #[cfg(unix)]
        {
            let marker_target = temporary.path().join("complete");
            std::fs::write(&marker_target, b"").unwrap();
            std::os::unix::fs::symlink(&marker_target, &marker).unwrap();
            assert!(backend
                .selected_install_root(&ctx, &version)
                .unwrap()
                .is_none());
            std::fs::remove_file(&marker).unwrap();
        }
        std::fs::write(&marker, b"").unwrap();

        let mut receipt = load_npm_receipt(&root).unwrap();
        receipt.package = "typescript".into();
        write_npm_receipt(&root, &receipt).unwrap();
        assert!(backend
            .selected_install_root(&ctx, &version)
            .unwrap()
            .is_none());

        receipt.package = backend.package().into();
        write_npm_receipt(&root, &receipt).unwrap();
        std::fs::remove_dir_all(ctx.dirs.install_path("node", TEST_NODE_VERSION)).unwrap();
        assert!(backend
            .selected_install_root(&ctx, &version)
            .unwrap()
            .is_none());
        assert!(backend
            .list_installed_for(&ctx, &version)
            .unwrap()
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn completed_selection_rejects_symlinked_or_oversized_receipt_and_native_lock() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");

        let isolated =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "prettier");
        let receipt_path = npm_receipt_path(&isolated);
        let receipt_copy = temporary.path().join("receipt.json");
        std::fs::copy(&receipt_path, &receipt_copy).unwrap();
        std::fs::remove_file(&receipt_path).unwrap();
        symlink(&receipt_copy, &receipt_path).unwrap();
        assert!(!backend
            .validate_completed_install(&ctx, &version, ToolScope::Project, &isolated)
            .unwrap());
        std::fs::remove_file(&receipt_path).unwrap();
        std::fs::write(
            &receipt_path,
            vec![b'x'; (NPM_INSTALL_RECEIPT_MAX_BYTES + 1) as usize],
        )
        .unwrap();
        assert!(!backend
            .validate_completed_install(&ctx, &version, ToolScope::Project, &isolated)
            .unwrap());

        // The native lockfile lives in a *project* install: `write_scope_fixture`
        // writes one only in that branch, because a global npm install
        // materializes into the prefix's node_modules and records no lock. This
        // leg previously asked the global fixture for that file and died on
        // `NotFound` before reaching its assertion -- invisibly, since the whole
        // test is unix-only and Windows never ran it.
        let locked_version = npm_test_version(&backend, "3.6.3");
        let locked = write_scope_fixture(
            &backend,
            &ctx,
            &locked_version,
            ToolScope::Project,
            "prettier",
        );
        let lock_path = locked.join(PROJECT_DIR).join(NPM_LOCKFILE_NAME);
        assert!(
            lock_path.is_file(),
            "the project fixture must carry a native lockfile to symlink: {}",
            lock_path.display()
        );
        let lock_copy = temporary.path().join("native-lock.yaml");
        std::fs::copy(&lock_path, &lock_copy).unwrap();
        // A regular lockfile must still be accepted, or the rejection below
        // would prove nothing about the symlink specifically.
        assert!(backend
            .validate_completed_install(&ctx, &locked_version, ToolScope::Project, &locked)
            .unwrap());
        std::fs::remove_file(&lock_path).unwrap();
        symlink(&lock_copy, &lock_path).unwrap();
        assert!(!backend
            .validate_completed_install(&ctx, &locked_version, ToolScope::Project, &locked)
            .unwrap());
    }

    #[test]
    fn installed_version_listing_preserves_manifest_node_identity_after_active_node_changes() {
        let temporary = tempfile::tempdir().unwrap();
        let mut ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let installed = npm_test_version_with_node(&backend, "3.6.2", "20.10.0");
        let root = write_scope_fixture(&backend, &ctx, &installed, ToolScope::Project, "prettier");
        write_node_fixture(&ctx, "22.14.0");
        ctx.config.tools.insert("node".into(), "22.14.0".into());

        let unbound = ToolVersion::new(backend.id(), "selection");
        assert_eq!(
            backend.list_installed_for(&ctx, &unbound).unwrap(),
            vec!["3.6.2"]
        );

        let selected = ToolVersion::new(backend.id(), "3.6.2");
        assert_ne!(
            backend.isolated_install_root_for(&ctx, &selected).unwrap(),
            root
        );
        assert!(backend
            .selected_install_root(&ctx, &selected)
            .unwrap()
            .is_none());

        assert_eq!(
            backend.selected_install_root(&ctx, &installed).unwrap(),
            Some(root)
        );
    }

    #[test]
    fn installed_identity_listing_preserves_manifest_node_identity_after_active_node_changes() {
        let temporary = tempfile::tempdir().unwrap();
        let mut ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let installed = npm_test_version_with_node(&backend, "3.6.2", "20.10.0");
        let root = write_scope_fixture(&backend, &ctx, &installed, ToolScope::Project, "prettier");
        write_node_fixture(&ctx, "22.14.0");
        ctx.config.tools.insert("node".into(), "22.14.0".into());

        let hint = ToolVersion::new(backend.id(), "selection");
        let candidates = backend.list_installed_identities_for(&ctx, &hint).unwrap();

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].version, "3.6.2");
        assert_eq!(
            candidates[0].options[LOCKED_NPM_NODE_VERSION_OPTION],
            "20.10.0"
        );
        assert_eq!(
            backend
                .where_install_root_for(&ctx, &candidates[0])
                .unwrap(),
            Some(root)
        );
    }

    #[test]
    fn same_version_option_and_runtime_variants_have_distinct_roots() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let baseline = npm_test_version(&backend, "3.6.2");
        let mut installer = baseline.clone();
        // Must differ from the baseline's effective installer so the two roots
        // are genuinely distinct.
        installer.options.insert("installer".into(), "pnpm".into());
        let mut builds = baseline.clone();
        builds
            .options
            .insert("allow_builds".into(), "esbuild".into());
        let mut newer_node = baseline.clone();
        newer_node
            .options
            .insert(LOCKED_NPM_NODE_VERSION_OPTION.into(), "22.14.0".into());

        let roots = [&baseline, &installer, &builds, &newer_node]
            .map(|version| backend.isolated_install_root_for(&ctx, version).unwrap());
        for left in 0..roots.len() {
            for right in left + 1..roots.len() {
                assert_ne!(roots[left], roots[right]);
            }
        }
    }

    #[tokio::test]
    async fn scopes_coexist_and_uninstall_commands_are_isolated() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let isolated =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "isolated-bin");
        let global = write_scope_fixture(&backend, &ctx, &version, ToolScope::Global, "global-bin");

        assert_eq!(
            backend.list_installed_for(&ctx, &version).unwrap(),
            vec!["3.6.2"]
        );
        assert_eq!(
            backend.where_install_root_for(&ctx, &version).unwrap(),
            Some(isolated.clone())
        );
        backend.uninstall(&ctx, &version).await.unwrap();
        assert!(!isolated.exists());
        assert!(global.exists());
        let global_version = with_scope(version.clone(), ToolScope::Global);
        assert_eq!(
            backend
                .where_install_root_for(&ctx, &global_version)
                .unwrap(),
            Some(global.clone())
        );
        assert!(backend.uninstall_global(&ctx, &global_version).unwrap());
        assert!(!global.exists());
    }

    #[test]
    fn explicit_scope_selects_only_that_install_root() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let isolated =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "isolated-bin");
        let global = write_scope_fixture(&backend, &ctx, &version, ToolScope::Global, "global-bin");

        let isolated_version = with_scope(version.clone(), ToolScope::Project);
        assert_eq!(
            backend
                .selected_install_root(&ctx, &isolated_version)
                .unwrap(),
            Some(isolated.clone())
        );
        assert_eq!(
            backend.bin_names(&ctx, &isolated_version).unwrap(),
            vec!["isolated-bin"]
        );

        let global_version = with_scope(version, ToolScope::Global);
        assert_eq!(
            backend
                .selected_install_root(&ctx, &global_version)
                .unwrap(),
            Some(global.clone())
        );
        assert_eq!(
            backend
                .where_install_root_for(&ctx, &global_version)
                .unwrap(),
            Some(global)
        );
        assert_eq!(
            backend.bin_names(&ctx, &global_version).unwrap(),
            vec!["global-bin"]
        );
    }

    #[test]
    fn scoped_queries_filter_versions_before_selection() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        write_scope_fixture(
            &backend,
            &ctx,
            &npm_test_version(&backend, "3.9.0"),
            ToolScope::Project,
            "isolated-bin",
        );
        write_scope_fixture(
            &backend,
            &ctx,
            &npm_test_version(&backend, "3.8.0"),
            ToolScope::Global,
            "global-bin",
        );

        let global = with_scope(
            npm_test_version(&backend, "identity-selection"),
            ToolScope::Global,
        );
        assert_eq!(
            backend.list_installed_for(&ctx, &global).unwrap(),
            vec!["3.8.0"]
        );

        let project = with_scope(
            npm_test_version(&backend, "identity-selection"),
            ToolScope::Project,
        );
        assert_eq!(
            backend.list_installed_for(&ctx, &project).unwrap(),
            vec!["3.9.0"]
        );
        assert_eq!(
            backend
                .list_installed_for(&ctx, &npm_test_version(&backend, "identity-selection"))
                .unwrap(),
            vec!["3.8.0", "3.9.0"]
        );
    }

    #[test]
    fn invalid_v2_manifest_scope_fails_closed() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let locator = backend
            .install_locator(&ctx, &version, ToolScope::Project)
            .unwrap();
        let isolated = locator.install_root();
        std::fs::create_dir_all(isolated).unwrap();
        let manifest = DynamicToolManifest::from_identity(locator.identity().clone()).unwrap();
        let mut value = serde_json::to_value(manifest).unwrap();
        value["identity"]["scope"] = serde_json::json!("future-scope");
        std::fs::write(
            DynamicToolManifest::manifest_path(isolated),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        std::fs::write(isolated.join(".osdk-complete"), b"").unwrap();

        assert!(backend.where_install_root_for(&ctx, &version).is_err());
        assert!(backend.list_installed_for(&ctx, &version).is_err());
    }

    #[test]
    fn explicit_scope_does_not_fall_back_to_the_other_root() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let isolated =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "isolated-bin");
        let global_version = with_scope(version.clone(), ToolScope::Global);
        assert!(backend
            .selected_install_root(&ctx, &global_version)
            .unwrap()
            .is_none());

        std::fs::remove_dir_all(&isolated).unwrap();
        write_scope_fixture(&backend, &ctx, &version, ToolScope::Global, "global-bin");
        let isolated_version = with_scope(version, ToolScope::Project);
        assert!(backend
            .selected_install_root(&ctx, &isolated_version)
            .unwrap()
            .is_none());
    }

    #[test]
    fn project_indirection_wins_over_a_global_direct_key_for_the_same_backend() {
        let temporary = tempfile::tempdir().unwrap();
        let mut ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let global_key = backend.id().to_string();
        let project_key = "tool.formatter".to_string();
        ctx.config.tools = BTreeMap::from([
            (global_key.clone(), "3.6.2".into()),
            (project_key.clone(), "npm:prettier@3.6.2".into()),
        ]);
        ctx.config.tool_origins = BTreeMap::from([
            (
                global_key.clone(),
                ToolConfigOrigin::GlobalConfig(temporary.path().join("config/config.toml")),
            ),
            (
                project_key,
                ToolConfigOrigin::ProjectConfig(temporary.path().join("project/osdk.toml")),
            ),
        ]);
        ctx.config
            .global_tool_configs
            .insert(global_key, crate::config::ToolConfigEntry::legacy("3.6.2"));
        let version = npm_test_version(&backend, "3.6.2");
        let isolated =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "isolated-bin");
        write_scope_fixture(&backend, &ctx, &version, ToolScope::Global, "global-bin");

        assert_eq!(
            backend.selected_install_root(&ctx, &version).unwrap(),
            Some(isolated)
        );
        assert_eq!(
            backend.bin_names(&ctx, &version).unwrap(),
            vec!["isolated-bin"]
        );
    }

    #[test]
    fn where_query_uses_config_provenance_and_explicit_scope_wins() {
        let temporary = tempfile::tempdir().unwrap();
        let mut ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let key = backend.id().to_string();
        ctx.config.tools.insert(key.clone(), "3.6.2".into());
        ctx.config.tool_origins.insert(
            key.clone(),
            ToolConfigOrigin::GlobalConfig(temporary.path().join("config/config.toml")),
        );
        ctx.config
            .global_tool_configs
            .insert(key, crate::config::ToolConfigEntry::legacy("3.6.2"));
        let version = npm_test_version(&backend, "3.6.2");
        let isolated =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "isolated-bin");
        let global = write_scope_fixture(&backend, &ctx, &version, ToolScope::Global, "global-bin");

        assert_eq!(
            backend.where_install_root_for(&ctx, &version).unwrap(),
            Some(global)
        );

        let mut explicit_project = version;
        explicit_project.options.insert(
            LOCKED_NPM_SCOPE_OPTION.into(),
            ToolScope::Project.as_str().into(),
        );
        assert_eq!(
            backend
                .where_install_root_for(&ctx, &explicit_project)
                .unwrap(),
            Some(isolated)
        );
    }

    fn write_legacy_inventory_fixture(root: &Path, id: &str, version: &str, scope: &str) {
        let bin = root.join("bin/prettier");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"legacy executable").unwrap();
        std::fs::write(
            root.join(crate::inventory::LEGACY_INVENTORY_FILE),
            serde_json::to_vec(&serde_json::json!({
                "schema": 2,
                "id": id,
                "version": version,
                "bins": [{"name": "prettier", "path": "bin/prettier"}],
                "metadata": {"scope": scope}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(root.join(".osdk-complete"), b"").unwrap();
    }

    #[tokio::test]
    async fn legacy_osdk_tool_inventory_is_never_reused_executed_or_uninstalled() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let legacy_isolated = backend.legacy_isolated_install_root(&ctx, &version.version);
        let legacy_global = backend.legacy_global_install_root_path(&ctx, &version.version);
        write_legacy_inventory_fixture(&legacy_isolated, backend.id(), &version.version, "project");
        write_legacy_inventory_fixture(&legacy_global, backend.id(), &version.version, "global");

        let identity = backend
            .install_identity(&ctx, &version, ToolScope::Project)
            .unwrap();
        assert!(!install_matches(
            &legacy_isolated,
            &identity,
            backend.package(),
            None,
            &BuildPolicy::Deny,
        )
        .unwrap());
        assert!(backend
            .where_install_root_for(&ctx, &version)
            .unwrap()
            .is_none());
        assert!(backend.bin_paths(&ctx, &version).unwrap().is_empty());
        assert!(backend.bin_names(&ctx, &version).is_err());

        let global_version = with_scope(version.clone(), ToolScope::Global);
        assert!(backend
            .where_install_root_for(&ctx, &global_version)
            .unwrap()
            .is_none());
        assert!(backend.bin_paths(&ctx, &global_version).unwrap().is_empty());
        assert!(backend.bin_names(&ctx, &global_version).is_err());
        assert!(backend
            .list_installed_for_scope(&ctx, ToolScope::Project)
            .unwrap()
            .is_empty());
        assert!(backend
            .list_installed_for_scope(&ctx, ToolScope::Global)
            .unwrap()
            .is_empty());
        assert!(backend
            .legacy_global_install_root(&ctx, &global_version)
            .unwrap()
            .is_none());

        backend.uninstall(&ctx, &version).await.unwrap();
        assert!(!backend.uninstall_global(&ctx, &global_version).unwrap());
        assert!(legacy_isolated
            .join(crate::inventory::LEGACY_INVENTORY_FILE)
            .is_file());
        assert!(legacy_global
            .join(crate::inventory::LEGACY_INVENTORY_FILE)
            .is_file());
    }

    #[test]
    fn package_install_dir_tracks_scope_layout() {
        let root = PathBuf::from("/tmp/install/project");
        assert_eq!(
            package_install_dir(&root, "prettier"),
            root.join("node_modules/prettier")
        );
        assert_eq!(
            package_install_dir(&root, "@antfu/ni"),
            root.join("node_modules/@antfu/ni")
        );
    }

    #[test]
    fn build_policy_is_deny_by_default_and_supports_package_allowlists() {
        let version = ToolVersion::new("npm:prettier", "3.0.0");
        assert_eq!(
            NpmPackageBackend::build_policy(&version).unwrap(),
            BuildPolicy::Deny
        );

        let mut version = version;
        version
            .options
            .insert("allow_builds".into(), "Sharp, esbuild, sharp".into());
        assert_eq!(
            NpmPackageBackend::build_policy(&version).unwrap(),
            BuildPolicy::Packages(vec!["esbuild".into(), "sharp".into()])
        );

        version.options.insert("allow_builds".into(), "true".into());
        assert_eq!(
            NpmPackageBackend::build_policy(&version).unwrap(),
            BuildPolicy::AllowAll
        );
    }

    #[test]
    fn project_manifest_records_only_explicit_build_allowlist() {
        let temporary = tempfile::tempdir().unwrap();
        NpmPackageBackend::write_project_manifest(
            temporary.path(),
            None,
            &BuildPolicy::Packages(vec!["esbuild".into(), "sharp".into()]),
        )
        .unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(temporary.path().join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["osdk"]["allowBuilds"]["esbuild"], true);
        assert_eq!(manifest["osdk"]["allowBuilds"]["sharp"], true);
        assert!(manifest.get("dependencies").is_none());
    }

    fn locked_version(backend: &str, package: &str, version: &str, lockfile: &str) -> ToolVersion {
        let mut tool = ToolVersion::new(backend, version);
        tool.options.insert(
            LOCKED_NPM_NODE_VERSION_OPTION.into(),
            TEST_NODE_VERSION.into(),
        );
        tool.options
            .insert(LOCKED_NPM_PACKAGE_OPTION.into(), package.into());
        tool.options
            .insert(LOCKED_NPM_LOCK_FORMAT_OPTION.into(), NPM_LOCK_FORMAT.into());
        tool.options.insert(
            LOCKED_NPM_LOCK_SHA256_OPTION.into(),
            pipeline::verify::hash_bytes(lockfile.as_bytes(), pipeline::HashAlgo::Sha256),
        );
        tool.options
            .insert(LOCKED_NPM_LOCKFILE_OPTION.into(), lockfile.into());
        tool
    }

    #[test]
    fn isolated_uninstall_only_checks_matching_versions() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temp.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let lockfile = npm_test_lockfile(backend.package(), "1.0.0", "sha512-fixture-integrity");
        let old = locked_version(backend.id(), backend.package(), "1.0.0", &lockfile);
        let selected = npm_test_version(&backend, "1.1.0");
        for version in [&old, &selected] {
            write_scope_fixture(&backend, &ctx, version, ToolScope::Project, "prettier");
        }
        for spec in ["1.1.0", "=1.1.0", "1.1"] {
            let candidates = backend
                .isolated_uninstall_candidates(&ctx, None, &VersionSpec::parse(spec))
                .unwrap();
            assert_eq!(candidates.len(), 1, "{spec}");
            assert_eq!(candidates[0].version, "1.1.0");
        }
    }

    #[test]
    fn inventory_checks_the_installed_schema_two_graph_against_its_identity() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temp.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let lockfile = npm_test_lockfile(backend.package(), "1.0.0", "sha512-fixture-integrity");
        let version = locked_version(backend.id(), backend.package(), "1.0.0", &lockfile);
        let root = write_scope_fixture(&backend, &ctx, &version, ToolScope::Project, "prettier");
        let lock = root.join(PROJECT_DIR).join(NPM_LOCKFILE_NAME);
        let candidates = || {
            backend
                .isolated_uninstall_candidates(&ctx, None, &VersionSpec::parse("1"))
                .unwrap()
        };

        assert_eq!(backend.list_installed(&ctx).unwrap(), ["1.0.0"]);
        let installed = candidates();
        assert_eq!(installed.len(), 1);
        assert_eq!(
            backend.where_install_root_for(&ctx, &installed[0]).unwrap(),
            Some(root.clone())
        );
        let mut partial = version.clone();
        partial.options.remove(LOCKED_NPM_LOCKFILE_OPTION);
        assert!(backend
            .validate_completed_install(&ctx, &partial, ToolScope::Project, &root)
            .is_err());

        // Even a receipt updated to agree with an edited graph cannot replace
        // the original graph hash in the identity-addressed install root.
        let receipt = load_npm_receipt(&root).unwrap();
        let mut changed = receipt.clone();
        std::fs::write(&lock, format!("{lockfile}\n")).unwrap();
        changed.graph_sha256 =
            Some(pipeline::verify::hash_file(&lock, pipeline::HashAlgo::Sha256).unwrap());
        write_npm_receipt(&root, &changed).unwrap();
        assert!(candidates().is_empty());
        write_npm_receipt(&root, &receipt).unwrap();
        std::fs::remove_file(&lock).unwrap();
        assert!(candidates().is_empty());
        std::fs::write(&lock, &lockfile).unwrap();
        assert_eq!(candidates().len(), 1);

        let other = npm_test_version(&backend, "1.0.0");
        write_scope_fixture(&backend, &ctx, &other, ToolScope::Project, "prettier");
        assert_eq!(candidates().len(), 2);
    }

    #[test]
    fn locked_graph_validates_identity_format_and_exact_bytes() {
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let lockfile = "{\"lockfileVersion\":3,\"packages\":{}}\n";
        let version = locked_version("npm:prettier", "prettier", "3.6.2", lockfile);
        assert_eq!(
            backend.locked_graph(&version).unwrap().unwrap().lockfile,
            lockfile
        );

        let mut mismatched_package = version.clone();
        mismatched_package
            .options
            .insert(LOCKED_NPM_PACKAGE_OPTION.into(), "typescript".into());
        assert!(backend
            .locked_graph(&mismatched_package)
            .unwrap_err()
            .to_string()
            .contains("identity mismatch"));

        let mut unsupported_format = version.clone();
        unsupported_format
            .options
            .insert(LOCKED_NPM_LOCK_FORMAT_OPTION.into(), "pnpm-v8".into());
        assert!(backend
            .locked_graph(&unsupported_format)
            .unwrap_err()
            .to_string()
            .contains("unsupported locked npm graph format"));

        let mut tampered = version;
        tampered.options.insert(
            LOCKED_NPM_LOCKFILE_OPTION.into(),
            "{\"lockfileVersion\":3,\"packages\":{},\"changed\":true}\n".into(),
        );
        assert!(matches!(
            backend.locked_graph(&tampered),
            Err(Error::ChecksumMismatch { .. })
        ));
    }

    /// Build a `package-lock.json` shaped the way npm actually writes one:
    /// `packages` keyed by install path, with `version`/`integrity` directly on
    /// the entry and the root project under the empty key.
    fn npm_test_lockfile(package: &str, version: &str, integrity: &str) -> String {
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "osdk-dynamic-npm-tool",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "osdk-dynamic-npm-tool",
                    "dependencies": { package: version },
                },
                format!("node_modules/{package}"): {
                    "version": version,
                    "resolved": format!(
                        "https://registry.example.test/{package}/-/tool-{version}.tgz"
                    ),
                    "integrity": integrity,
                },
            },
        }))
        .unwrap()
    }

    fn write_reusable_install(
        backend: &NpmPackageBackend,
        ctx: &Ctx,
        version: &ToolVersion,
        build_policy: &BuildPolicy,
        lockfile: &str,
    ) -> PathBuf {
        let install_root = backend.isolated_install_root_for(ctx, version).unwrap();
        let project_dir = install_root.join(PROJECT_DIR);
        NpmPackageBackend::write_project_manifest(
            &project_dir,
            Some((backend.package(), &version.version)),
            build_policy,
        )
        .unwrap();
        std::fs::write(project_dir.join(NPM_LOCKFILE_NAME), lockfile).unwrap();
        std::fs::create_dir_all(package_install_dir(&project_dir, backend.package())).unwrap();
        std::fs::create_dir_all(project_dir.join("node_modules/.bin")).unwrap();
        let bin = project_dir.join("node_modules/.bin/fixture");
        std::fs::write(&bin, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        write_node_fixture(ctx, &version.options[LOCKED_NPM_NODE_VERSION_OPTION]);
        let graph_identity =
            npm_graph_identity(&project_dir, backend.package(), &version.version).unwrap();
        let mut manifest = DynamicToolManifest::from_identity(
            backend
                .install_identity(ctx, version, ToolScope::Project)
                .unwrap(),
        )
        .unwrap();
        manifest.bins = vec![DynamicToolBin {
            name: "fixture".into(),
            path: "project/node_modules/.bin/fixture".into(),
            ..Default::default()
        }];
        manifest.write_atomic(&install_root).unwrap();
        write_npm_receipt(
            &install_root,
            &NpmInstallReceipt {
                schema: NPM_INSTALL_RECEIPT_SCHEMA,
                provider: PROVIDER.into(),
                package: backend.package().into(),
                installer: ISOLATED_INSTALLER.into(),
                node_version: version.options[LOCKED_NPM_NODE_VERSION_OPTION].clone(),
                build_policy: build_policy.identity(),
                graph_sha256: Some(graph_identity.sha256),
                root_integrity: Some(graph_identity.root_integrity),
                root_source: Some(graph_identity.root_source),
                native_lock_format: None,
                native_lock_sha256: None,
            },
        )
        .unwrap();
        std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();
        install_root
    }

    #[test]
    fn completed_install_is_reused_only_for_exact_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let lockfile = npm_test_lockfile(
            "prettier",
            "3.6.2",
            "sha512-I7AIg5boAr5R0FFtJ6rCfD+LFsWHp81dolrFD8S79U9tb8Az2nGrJncnMSnys+bpQJfRUzqs9hnA81OAA3hCuQ==",
        );
        let version = locked_version("npm:prettier", "prettier", "3.6.2", &lockfile);
        let install_root =
            write_reusable_install(&backend, &ctx, &version, &BuildPolicy::Deny, &lockfile);
        let graph = LockedNpmGraph {
            lockfile: &lockfile,
        };
        let identity = backend
            .install_identity(&ctx, &version, ToolScope::Project)
            .unwrap();

        assert!(install_matches(
            &install_root,
            &identity,
            "prettier",
            Some(&graph),
            &BuildPolicy::Deny,
        )
        .unwrap());
        for (tool, package, requested_version, node) in [
            ("npm:typescript", "prettier", "3.6.2", TEST_NODE_VERSION),
            ("npm:prettier", "typescript", "3.6.2", TEST_NODE_VERSION),
            ("npm:prettier", "prettier", "3.6.1", TEST_NODE_VERSION),
            ("npm:prettier", "prettier", "3.6.2", "20.9.0"),
        ] {
            let options = BTreeMap::from([(LOCKED_NPM_NODE_VERSION_OPTION.into(), node.into())]);
            let mismatched_identity = InstallIdentity::new(
                tool,
                requested_version,
                ctx.platform.to_string(),
                InstallScope::Isolated,
                &options,
                vec![InstallDependency {
                    kind: InstallDependencyKind::Runtime,
                    id: "node".into(),
                    version: node.into(),
                    identity: None,
                }],
                identity.materials.clone(),
            )
            .unwrap();
            assert!(!install_matches(
                &install_root,
                &mismatched_identity,
                package,
                Some(&graph),
                &BuildPolicy::Deny,
            )
            .unwrap());
        }
        assert!(!install_matches(
            &install_root,
            &identity,
            "prettier",
            Some(&LockedNpmGraph {
                lockfile: "different"
            }),
            &BuildPolicy::Deny,
        )
        .unwrap());
        let changed_build_identity = InstallIdentity::new(
            backend.id(),
            &version.version,
            ctx.platform.to_string(),
            InstallScope::Isolated,
            &BTreeMap::from([
                (
                    LOCKED_NPM_NODE_VERSION_OPTION.into(),
                    TEST_NODE_VERSION.into(),
                ),
                ("allow_builds".into(), "esbuild".into()),
            ]),
            identity.dependencies.clone(),
            identity.materials.clone(),
        )
        .unwrap();
        assert!(!install_matches(
            &install_root,
            &changed_build_identity,
            "prettier",
            Some(&graph),
            &BuildPolicy::Packages(vec!["esbuild".into()]),
        )
        .unwrap());

        let changed_installer_identity = InstallIdentity::new(
            backend.id(),
            &version.version,
            ctx.platform.to_string(),
            InstallScope::Isolated,
            // Must differ from the baseline identity's installer, otherwise this
            // asserts nothing.
            &BTreeMap::from([("installer".into(), "pnpm".into())]),
            identity.dependencies.clone(),
            identity.materials.clone(),
        )
        .unwrap();
        assert!(!install_matches(
            &install_root,
            &changed_installer_identity,
            "prettier",
            Some(&graph),
            &BuildPolicy::Deny,
        )
        .unwrap());
        let default_spelling_identity = InstallIdentity::new(
            backend.id(),
            &version.version,
            ctx.platform.to_string(),
            InstallScope::Isolated,
            &BTreeMap::from([("allow_builds".into(), "false".into())]),
            identity.dependencies.clone(),
            identity.materials.clone(),
        )
        .unwrap();
        assert!(install_matches(
            &install_root,
            &default_spelling_identity,
            "prettier",
            Some(&graph),
            &BuildPolicy::Deny,
        )
        .unwrap());
    }

    #[test]
    fn pinned_registry_is_material_only_for_project_npm_installs() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = offline_test_ctx(temp.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        ctx.config.sources.per_tool.insert(
            backend.id().into(),
            crate::config::ToolSources {
                pin: Some("npm".into()),
                ..Default::default()
            },
        );
        let mut tv = npm_test_version(&backend, "3.6.2");
        for (recorded, expected) in [
            (None, "https://registry.npmjs.org"),
            (
                Some("https://recorded.example.test"),
                "https://recorded.example.test",
            ),
        ] {
            if let Some(registry) = recorded {
                tv.options
                    .insert("__osdk_npm_registry".into(), registry.into());
            }
            let global = backend
                .install_identity(&ctx, &tv, ToolScope::Global)
                .unwrap();
            assert!(global.materials.is_empty());
            let project = backend
                .install_identity(&ctx, &tv, ToolScope::Project)
                .unwrap();
            assert_eq!(project.materials.get("registry").unwrap(), expected);
        }
    }

    #[test]
    fn explicit_source_reuse_checks_legacy_npmrc_and_registry_identity() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temp.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let tv = npm_test_version(&backend, "3.6.2");
        let mut identity = backend
            .install_identity(&ctx, &tv, ToolScope::Project)
            .unwrap();
        let source = Source::official("npm", "https://registry.npmjs.org/");
        assert!(!backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
        std::fs::create_dir(temp.path().join(PROJECT_DIR)).unwrap();
        std::fs::write(
            temp.path().join(PROJECT_DIR).join(".npmrc"),
            "registry=https://registry.npmjs.org/\n",
        )
        .unwrap();
        assert!(backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
        identity
            .materials
            .insert("registry".into(), "https://registry.npmjs.org.evil".into());
        assert!(!backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
        identity
            .materials
            .insert("registry".into(), "https://registry.npmjs.org".into());
        assert!(backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
    }

    #[test]
    fn unlocked_reuse_validates_persisted_graph_and_root_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let lockfile = npm_test_lockfile("prettier", "3.6.2", "sha512-root-integrity");
        let version = npm_test_version(&backend, "3.6.2");
        let install_root =
            write_reusable_install(&backend, &ctx, &version, &BuildPolicy::Deny, &lockfile);
        let identity = backend
            .install_identity(&ctx, &version, ToolScope::Project)
            .unwrap();
        assert!(install_matches(
            &install_root,
            &identity,
            "prettier",
            None,
            &BuildPolicy::Deny,
        )
        .unwrap());

        let tampered = lockfile.replace("sha512-root-integrity", "sha512-tampered");
        std::fs::write(
            install_root.join(PROJECT_DIR).join(NPM_LOCKFILE_NAME),
            tampered,
        )
        .unwrap();
        assert!(!install_matches(
            &install_root,
            &identity,
            "prettier",
            None,
            &BuildPolicy::Deny,
        )
        .unwrap());
    }

    #[test]
    fn graph_identity_reads_scoped_root_from_a_package_lock() {
        let temporary = tempfile::tempdir().unwrap();
        let project_dir = temporary.path().join("project");
        std::fs::create_dir_all(&project_dir).unwrap();
        // A scoped name keeps its slash in the install path, so the lookup key
        // is `node_modules/@scope/tool` rather than a flattened variant.
        let lockfile = serde_json::json!({
            "name": "osdk-dynamic-npm-tool",
            "lockfileVersion": 3,
            "packages": {
                "": { "name": "osdk-dynamic-npm-tool" },
                "node_modules/@scope/tool": {
                    "version": "1.2.3",
                    "resolved": "https://registry.example.test/tool.tgz",
                    "integrity": "sha512-root",
                },
            },
        })
        .to_string();
        std::fs::write(project_dir.join(NPM_LOCKFILE_NAME), &lockfile).unwrap();

        let identity = npm_graph_identity(&project_dir, "@scope/tool", "1.2.3").unwrap();
        assert_eq!(identity.root_integrity, "sha512-root");
        assert_eq!(
            identity.root_source,
            "https://registry.example.test/tool.tgz"
        );
    }

    #[test]
    fn unlocked_graph_identity_must_match_registry_sri_and_known_tarball() {
        let integrity = "sha512-I7AIg5boAr5R0FFtJ6rCfD+LFsWHp81dolrFD8S79U9tb8Az2nGrJncnMSnys+bpQJfRUzqs9hnA81OAA3hCuQ==";
        let expected = pipeline::verify::parse_sri(integrity).unwrap();
        let tarball = "https://registry.example.test/prettier/-/prettier-3.6.2.tgz";
        let identity = NpmGraphIdentity {
            sha256: "graph".into(),
            root_integrity: integrity.into(),
            root_source: tarball.into(),
            root_tarball: Some(tarball.into()),
        };
        assert!(validate_unlocked_graph_identity(
            &identity,
            &expected,
            &[tarball.into()],
            "prettier",
            "3.6.2"
        )
        .is_ok());

        let mut mismatched_integrity = identity.clone();
        mismatched_integrity.root_integrity = "sha256-YWJj".into();
        assert!(matches!(
            validate_unlocked_graph_identity(
                &mismatched_integrity,
                &expected,
                &[tarball.into()],
                "prettier",
                "3.6.2"
            ),
            Err(Error::ChecksumMismatch { .. })
        ));

        let mut mismatched_source = identity;
        mismatched_source.root_tarball = Some("https://evil.example.test/tool.tgz".into());
        assert!(validate_unlocked_graph_identity(
            &mismatched_source,
            &expected,
            &[tarball.into()],
            "prettier",
            "3.6.2"
        )
        .is_err());
    }

    #[test]
    fn locked_graph_rejects_partial_and_noncanonical_digests() {
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let mut partial = ToolVersion::new("npm:prettier", "3.6.2");
        partial
            .options
            .insert(LOCKED_NPM_PACKAGE_OPTION.into(), "prettier".into());
        assert!(backend.locked_graph(&partial).unwrap().is_none());

        partial
            .options
            .insert(LOCKED_NPM_LOCK_FORMAT_OPTION.into(), NPM_LOCK_FORMAT.into());
        assert!(backend
            .locked_graph(&partial)
            .unwrap_err()
            .to_string()
            .contains(LOCKED_NPM_LOCK_SHA256_OPTION));

        let lockfile = "{\"lockfileVersion\":3,\"packages\":{}}\n";
        let mut uppercase = locked_version("npm:prettier", "prettier", "3.6.2", lockfile);
        let digest = uppercase.options[LOCKED_NPM_LOCK_SHA256_OPTION].to_uppercase();
        uppercase
            .options
            .insert(LOCKED_NPM_LOCK_SHA256_OPTION.into(), digest);
        assert!(backend
            .locked_graph(&uppercase)
            .unwrap_err()
            .to_string()
            .contains("invalid SHA-256"));
    }

    #[test]
    fn restoring_locked_project_preserves_lock_bytes_and_exact_manifest_policy() {
        let temporary = tempfile::tempdir().unwrap();
        let backend = NpmPackageBackend::from_id("npm:@antfu/ni").unwrap();
        let lockfile = "{\"lockfileVersion\":3,\"packages\":{}}\n";
        let version = locked_version("npm:@antfu/ni", "@antfu/ni", "0.21.12", lockfile);
        let graph = backend.locked_graph(&version).unwrap().unwrap();
        backend
            .restore_locked_project(
                temporary.path(),
                &version,
                &BuildPolicy::Packages(vec!["esbuild".into()]),
                &graph,
            )
            .unwrap();

        let package_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(temporary.path().join("package.json")).unwrap())
                .unwrap();
        assert_eq!(package_json["dependencies"]["@antfu/ni"], "0.21.12");
        assert_eq!(package_json["osdk"]["allowBuilds"]["esbuild"], true);
        assert_eq!(
            std::fs::read(temporary.path().join(NPM_LOCKFILE_NAME)).unwrap(),
            lockfile.as_bytes()
        );
    }

    #[test]
    fn a_global_npm_tool_keeps_the_global_node_inside_a_project() {
        let temporary = tempfile::tempdir().unwrap();
        let mut ctx = offline_test_ctx(temporary.path());
        for version in ["20.20.2", "22.23.4"] {
            let root = ctx.dirs.install_path("node", version);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(".osdk-complete"), b"").unwrap();
        }
        // Merged view: the project's pin wins; the global layer keeps 22.
        ctx.config.tools.insert("node".into(), "20".into());
        ctx.config.global_tools.insert("node".into(), "22".into());

        assert_eq!(
            selected_node_version_for(&ctx, ToolScope::Project).as_deref(),
            Some("20.20.2")
        );
        assert_eq!(
            selected_node_version_for(&ctx, ToolScope::Global).as_deref(),
            Some("22.23.4")
        );
        let backend = NpmPackageBackend::from_id("npm:cowsay").unwrap();
        let identity = backend
            .install_identity(
                &ctx,
                &ToolVersion::new("npm:cowsay", "1.6.0"),
                ToolScope::Global,
            )
            .unwrap();
        assert_eq!(exact_node_dependency(&identity), Some("22.23.4"));
    }

    fn offline_test_ctx(root: &Path) -> Ctx {
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
            "OSDK_STORE_DIR" => Some(root.join("store").display().to_string()),
            _ => None,
        })
        .unwrap();
        let settings = crate::config::Settings {
            offline: true,
            ..Default::default()
        };
        Ctx {
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            dirs,
            platform: crate::platform::Platform::current(),
            config: crate::config::Config {
                settings,
                sources: Default::default(),
                tools: Default::default(),
                tool_configs: Default::default(),
                global_tools: Default::default(),
                global_tool_configs: Default::default(),
                tool_origins: Default::default(),
                tool_aliases: Default::default(),
                project_config_path: None,
                excluded_tools: Default::default(),
                ..Default::default()
            },
            client: reqwest::Client::new(),
            show_progress: false,
        }
    }

    #[tokio::test]
    async fn offline_install_without_graph_fails_before_metadata_or_node_access() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let install_root = backend.isolated_install_root_for(&ctx, &version).unwrap();

        let error = backend
            .install(&InstallCtx { ctx: &ctx }, &version)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("without a locked npm dependency graph"));
        assert!(!install_root.exists());
    }

    #[tokio::test]
    async fn marker_only_offline_install_is_not_reused() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let install_root = backend.isolated_install_root_for(&ctx, &version).unwrap();
        std::fs::create_dir_all(&install_root).unwrap();
        std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();

        let error = backend
            .install(&InstallCtx { ctx: &ctx }, &version)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("managed Node 20.10.0 has no executable bin directory"));
        assert!(!DynamicToolManifest::manifest_path(&install_root).exists());
    }

    #[test]
    fn writes_and_removes_project_npmrc() {
        let temporary = tempfile::tempdir().unwrap();
        NpmPackageBackend::write_project_npmrc(
            temporary.path(),
            Some("https://registry.example.test/"),
        )
        .unwrap();
        let npmrc = temporary.path().join(".npmrc");
        assert_eq!(
            std::fs::read_to_string(&npmrc).unwrap(),
            "registry=https://registry.example.test/\n"
        );

        NpmPackageBackend::write_project_npmrc(temporary.path(), None).unwrap();
        assert!(!npmrc.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lock_only_resolution_retries_each_registry_without_running_scripts() {
        use std::os::unix::fs::PermissionsExt;

        const CHILD: &str = "OSDK_NPM_LOCK_RETRY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let state = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .env_clear()
                .args([
                    "--exact",
                    "backend::npm_package::tests::lock_only_resolution_retries_each_registry_without_running_scripts",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("PATH", "")
                .current_dir(state.path());
            for (key, directory) in [
                ("HOME", "home"),
                ("USERPROFILE", "home"),
                ("CARGO_HOME", "cargo"),
                ("RUSTUP_HOME", "rustup"),
                ("CARGO_TARGET_DIR", "target"),
                ("OSDK_DATA_DIR", "data"),
                ("OSDK_CACHE_DIR", "cache"),
                ("OSDK_CONFIG_DIR", "config"),
                ("OSDK_STORE_DIR", "store"),
                ("OSDK_INSTALL_DIR", "installs"),
                ("TMPDIR", "tmp"),
            ] {
                let path = state.path().join(directory);
                std::fs::create_dir_all(&path).unwrap();
                child.env(key, path);
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "isolated npm retry test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let ancestor = tempfile::tempdir().unwrap();
        // Reading this decoy would replace both fixture registries with one.
        std::fs::write(
            ancestor.path().join(".npmrc"),
            "registry=https://ancestor.example/\n",
        )
        .unwrap();
        let temporary = tempfile::tempdir_in(ancestor.path()).unwrap();
        crate::package_registry::confine_ancestor_scan(temporary.path());
        let mut ctx = offline_test_ctx(temporary.path());
        ctx.config.settings.offline = false;
        ctx.config.sources.selection = crate::source::Selection::Ordered;
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        ctx.config.sources.per_tool.insert(
            backend.id().into(),
            crate::config::ToolSources {
                disable: vec!["npmmirror".into(), "npm".into()],
                custom: vec![
                    Source::mirror("bad", "https://bad.example/", 0),
                    Source::mirror("good", "https://good.example/", 10),
                ],
                ..Default::default()
            },
        );
        let version = npm_test_version(&backend, "3.6.2");
        let node_bin = write_node_fixture(&ctx, TEST_NODE_VERSION)
            .parent()
            .unwrap()
            .to_path_buf();
        let npm = node_bin.join("npm");
        let log = temporary.path().join("npm-lock-sources.log");
        std::fs::write(
            &npm,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in *bad.example*) exit 7 ;; esac\nprintf '%s\\n' '{{\"lockfileVersion\":3,\"packages\":{{}}}}' > package-lock.json\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();

        let lockfile = backend.prepare_lock_graph(&ctx, &version).await.unwrap();

        assert!(lockfile.is_file());
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert!(calls.lines().next().unwrap().contains("bad.example"));
        assert!(calls.lines().nth(1).unwrap().contains("good.example"));
        assert!(calls.lines().all(|line| line.contains("--ignore-scripts")));
    }

    #[cfg(unix)]
    #[test]
    fn discovers_bins_inside_install_root() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let install_root = temporary.path().join("installs/npm/prettier/3.0.0");
        let package_dir = install_root.join("project/node_modules/prettier/bin");
        let bin_dir = install_root.join("project/node_modules/.bin");
        std::fs::create_dir_all(&package_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script = package_dir.join("prettier.js");
        std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        symlink("../prettier/bin/prettier.js", bin_dir.join("prettier")).unwrap();

        let bins = discover_bins(&install_root, &bin_dir).unwrap();
        assert_eq!(
            bins,
            vec![DynamicToolBin {
                name: "prettier".into(),
                path: "project/node_modules/prettier/bin/prettier.js".into(),
                ..Default::default()
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn discovers_project_and_global_bins_through_aliased_install_root() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let physical_parent = temporary.path().join("physical");
        let aliased_parent = temporary.path().join("aliased");
        std::fs::create_dir_all(&physical_parent).unwrap();
        symlink(&physical_parent, &aliased_parent).unwrap();

        let install_root = aliased_parent.join("install");
        let physical_install_root = physical_parent.join("install");
        let package_dir = physical_install_root.join("project/node_modules/prettier/bin");
        let project_bin_dir = physical_install_root.join("project/node_modules/.bin");
        let global_bin_dir = physical_install_root.join("bin");
        std::fs::create_dir_all(&package_dir).unwrap();
        std::fs::create_dir_all(&project_bin_dir).unwrap();
        std::fs::create_dir_all(&global_bin_dir).unwrap();
        let script = package_dir.join("prettier.js");
        std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        symlink(
            "../prettier/bin/prettier.js",
            project_bin_dir.join("prettier"),
        )
        .unwrap();
        symlink(
            "../project/node_modules/prettier/bin/prettier.js",
            global_bin_dir.join("prettier"),
        )
        .unwrap();

        assert_eq!(
            discover_bins(&install_root, &project_bin_dir).unwrap(),
            vec![DynamicToolBin {
                name: "prettier".into(),
                path: "project/node_modules/prettier/bin/prettier.js".into(),
                ..Default::default()
            }]
        );
        assert_eq!(
            discover_global_bins(&install_root, &global_bin_dir).unwrap(),
            vec![DynamicToolBin {
                name: "prettier".into(),
                path: "bin/prettier".into(),
                ..Default::default()
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn global_inventory_drives_native_bin_paths_after_restart() {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = with_scope(npm_test_version(&backend, "3.6.2"), ToolScope::Global);
        let install_root =
            write_scope_fixture(&backend, &ctx, &version, ToolScope::Global, "prettier");
        let bin_dir = install_root.join("bin");

        assert_eq!(backend.bin_paths(&ctx, &version).unwrap(), vec![bin_dir]);
        assert_eq!(
            backend.bin_names(&ctx, &version).unwrap(),
            vec!["prettier".to_string()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_bins_that_escape_install_root() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let install_root = temporary.path().join("installs/npm/prettier/3.0.0");
        let bin_dir = install_root.join("project/node_modules/.bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let outside_script = outside.path().join("prettier.js");
        std::fs::write(&outside_script, "#!/usr/bin/env node\n").unwrap();
        symlink(&outside_script, bin_dir.join("prettier")).unwrap();

        let error = discover_bins(&install_root, &bin_dir).unwrap_err();
        assert!(error.to_string().contains("outside install root"));

        let global_bin_dir = install_root.join("bin");
        std::fs::create_dir_all(&global_bin_dir).unwrap();
        symlink(&outside_script, global_bin_dir.join("prettier")).unwrap();
        let error = discover_global_bins(&install_root, &global_bin_dir).unwrap_err();
        assert!(error.to_string().contains("outside install root"));
    }

    #[test]
    fn manifest_records_install_identity_and_receipt_records_graph_evidence() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let data_root = root.join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let data_root = std::fs::canonicalize(data_root).unwrap();
        let graph_identity = NpmGraphIdentity {
            sha256: "graph-sha256".into(),
            root_integrity: "sha512-root-integrity".into(),
            root_source: "npm-registry".into(),
            root_tarball: None,
        };
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(data_root.display().to_string()),
            "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        let ctx = Ctx {
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            dirs,
            platform: crate::platform::Platform::current(),
            config: crate::config::Config {
                settings: crate::config::Settings::default(),
                sources: Default::default(),
                tools: Default::default(),
                tool_configs: Default::default(),
                global_tools: Default::default(),
                global_tool_configs: Default::default(),
                tool_origins: Default::default(),
                tool_aliases: Default::default(),
                project_config_path: None,
                excluded_tools: Default::default(),
                ..Default::default()
            },
            client: reqwest::Client::new(),
            show_progress: false,
        };
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version_with_node(&backend, "3.0.0", "24.0.0");
        let install_root = backend.isolated_install_root_for(&ctx, &version).unwrap();
        let bin_dir = install_root.join("project/node_modules/.bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let package_dir = install_root.join("project/node_modules/prettier/bin");
            std::fs::create_dir_all(&package_dir).unwrap();
            let script = package_dir.join("prettier.js");
            std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
            symlink("../prettier/bin/prettier.js", bin_dir.join("prettier")).unwrap();
        }
        #[cfg(windows)]
        {
            let package_dir = install_root.join("project/node_modules/prettier/bin");
            std::fs::create_dir_all(&package_dir).unwrap();
            let script = package_dir.join("prettier.js");
            std::fs::write(&script, "console.log('ok')\n").unwrap();
            std::fs::write(bin_dir.join("prettier.cmd"), "@echo off\r\n").unwrap();
        }

        let manifest = backend
            .build_manifest(
                &ctx,
                &version,
                &install_root,
                &bin_dir,
                "24.0.0",
                &BuildPolicy::Deny,
                &graph_identity,
            )
            .unwrap();

        assert_eq!(
            manifest.identity,
            backend
                .install_identity(&ctx, &version, ToolScope::Project)
                .unwrap()
        );
        assert_eq!(manifest.schema, 1);
        let receipt = load_npm_receipt(&install_root).unwrap();
        assert_eq!(
            receipt,
            NpmInstallReceipt {
                schema: 1,
                provider: PROVIDER.into(),
                package: "prettier".into(),
                installer: ISOLATED_INSTALLER.into(),
                node_version: "24.0.0".into(),
                build_policy: "deny".into(),
                graph_sha256: Some("graph-sha256".into()),
                root_integrity: Some("sha512-root-integrity".into()),
                root_source: Some("npm-registry".into()),
                native_lock_format: None,
                native_lock_sha256: None,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn finalize_global_install_at_publishes_only_the_supplied_root() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let ctx = offline_test_ctx(temporary.path());
        let backend = NpmPackageBackend::from_id("npm:prettier").unwrap();
        let version = npm_test_version(&backend, "3.6.2");
        let staging = temporary.path().join("stage");
        let package = staging.join("project/node_modules/prettier");
        let bin_dir = staging.join("bin");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"prettier","version":"3.6.2"}"#,
        )
        .unwrap();
        let executable = bin_dir.join("prettier");
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();

        let manifest = backend
            .finalize_global_install_at(
                &ctx,
                &version,
                &staging,
                &bin_dir,
                "20.10.0",
                "pnpm",
                Some(("pnpm-v9", "digest")),
            )
            .unwrap();

        assert_eq!(manifest.identity.scope, InstallScope::Global);
        assert_eq!(
            manifest.identity,
            backend
                .install_identity(&ctx, &version, ToolScope::Global)
                .unwrap()
        );
        assert!(DynamicToolManifest::manifest_path(&staging).is_file());
        assert!(staging.join(".osdk-complete").is_file());
        let integrity = crate::store::manifest::Manifest::load(&staging).unwrap();
        assert!(!integrity.files.is_empty());
        assert!(integrity.verify(&staging).unwrap().is_empty());
        assert_eq!(
            load_npm_receipt(&staging).unwrap(),
            NpmInstallReceipt {
                schema: 1,
                provider: PROVIDER.into(),
                package: "prettier".into(),
                // The installer actually used, not ISOLATED_INSTALLER: that
                // constant is the fixed value for project-scoped installs, which
                // always go through the synthetic project. A global install runs
                // under the manager it was given, and the receipt has to say so
                // because reuse matches on it.
                installer: "pnpm".into(),
                node_version: TEST_NODE_VERSION.into(),
                build_policy: "deny".into(),
                graph_sha256: None,
                root_integrity: None,
                root_source: None,
                native_lock_format: Some("pnpm-v9".into()),
                native_lock_sha256: Some("digest".into()),
            }
        );
        assert!(!backend
            .global_install_root_for(&ctx, &version)
            .unwrap()
            .exists());
        assert!(!backend
            .isolated_install_root_for(&ctx, &version)
            .unwrap()
            .exists());
    }
}
