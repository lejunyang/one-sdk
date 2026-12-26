//! The `Backend` trait — the uniform contract every SDK implements — plus the
//! shared contexts and the backend registry.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use crate::config::Config;
use crate::dirs::Dirs;
use crate::error::{Error, Result};
use crate::platform::Platform;
use crate::source::Source;
use crate::store::Cas;
use crate::version::{ToolRequest, ToolVersion, VersionInfo};

pub mod android;
#[cfg(feature = "install")]
mod archive_command;
pub mod bun;
pub mod cargo_package;
pub mod conda;
#[cfg(test)]
mod contract;
pub mod declarative;
pub mod deno;
pub mod dynamic;
pub mod github;
mod github_asset;
pub mod go;
pub(crate) mod go_env;
#[cfg(test)]
mod go_module_proxy_tests;
pub mod go_package;
pub mod http;
pub mod java;
pub mod jvm_tools;
pub mod native_npm;
pub mod native_tool;
pub mod node;
#[cfg(feature = "install")]
mod node_launchers;
pub mod npm_cli;
pub mod npm_package;
pub mod pnpm;
pub mod pypi;
#[cfg(feature = "install")]
mod pypi_native;
pub mod python;
mod python_catalog;
mod python_releases;
pub mod registry;
pub mod rust;
pub mod yarn;
pub mod zig;

/// Read-only context available to every backend operation.
pub struct Ctx {
    pub dirs: Dirs,
    pub platform: Platform,
    pub config: Config,
    pub client: reqwest::Client,
    pub cas: Arc<Cas>,
    pub show_progress: bool,
}

/// Context for an install (adds progress preference; the pipeline handles locks).
pub struct InstallCtx<'a> {
    pub ctx: &'a Ctx,
}

/// The uniform interface for every SDK. Archive-based backends run the shared
/// pipeline in `install`; delegate backends (rustup/corepack) shell out.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Canonical id, e.g. "node", "go", "python".
    fn id(&self) -> &str;

    /// Alternate names accepted on the CLI (e.g. "nodejs" -> "node").
    fn aliases(&self) -> &[&str] {
        &[]
    }

    /// The default source list for this backend (official + mirrors).
    fn default_sources(&self) -> Vec<Source>;

    /// A representative small URL used to speed-probe a source. Given a source's
    /// download base, return a URL to fetch for measuring throughput.
    fn probe_url(&self, ctx: &Ctx, source: &Source) -> Option<String>;

    /// Narrow the configured candidates before any source probes or downloads.
    #[cfg(feature = "install")]
    fn restrict_sources(&self, _ctx: &Ctx, sources: Vec<Source>) -> Result<Vec<Source>> {
        Ok(sources)
    }

    /// Verify local provenance before reusing an install with an explicit source.
    /// The default requires an artifact receipt; backends publishing native
    /// receipts must interpret their own source identity instead.
    #[cfg(feature = "install")]
    fn install_matches_source(
        &self,
        _ctx: &Ctx,
        _tv: &ToolVersion,
        install_root: &std::path::Path,
        _identity: &crate::tool::InstallIdentity,
        source: &Source,
    ) -> Result<bool> {
        Ok(
            crate::pipeline::artifact_receipt_at(install_root).is_some_and(|receipt| {
                crate::source::url_is_under_base(&receipt.url, &source.download_url)
            }),
        )
    }

    /// The native environment variables that point this toolchain at a mirror,
    /// if it has any. Returning `Some` opts the backend into ranking an ambient
    /// value alongside its built-in sources; see [`crate::source::env`].
    ///
    /// Most backends have no such variable and use the default. This method is
    /// intentionally not behind the `install` feature because source selection
    /// also runs for delegated commands that the shim can reach.
    fn env_mirror(&self) -> Option<crate::source::env::EnvMirror<'static>> {
        None
    }

    /// Reject an ambient endpoint that this toolchain could not use anyway, so a
    /// malformed value is reported as configuration rather than as an unreachable
    /// mirror. Only consulted when [`Backend::env_mirror`] returns `Some`.
    fn validate_env_endpoint(&self, url: &str) -> Result<()> {
        crate::source::env::validate_https_endpoint(url)
    }

    #[cfg(feature = "install")]
    /// List installable versions (typically parsed from a remote index).
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>>;

    #[cfg(feature = "install")]
    /// Resolve a request (e.g. `20`, `lts`) to a concrete version.
    async fn resolve_version(&self, ctx: &Ctx, req: &ToolRequest) -> Result<ToolVersion> {
        // Default implementation: resolve against list_remote_versions.
        use crate::version::{select_version, VersionSpec};
        if let VersionSpec::Exact(v) = &req.spec {
            let mut tv = ToolVersion::new(self.id(), v.clone());
            tv.options = req.options.clone();
            return Ok(tv);
        }
        let versions = self.list_remote_versions(ctx).await?;
        let chosen = select_version(&req.spec, &versions).ok_or_else(|| Error::VersionResolve {
            tool: self.id().to_string(),
            spec: req.spec.to_string(),
            // `select_version` applies no pre-release filter, so a miss here
            // is a miss under any policy.
            hint: Some(crate::version::no_match_hint(
                &req.spec,
                &versions,
                crate::config::PrereleasePolicy::Allow,
            )),
        })?;
        let mut tv = ToolVersion::new(self.id(), chosen.version.clone());
        tv.options = req.options.clone();
        Ok(tv)
    }

    #[cfg(feature = "install")]
    /// Install a concrete version under a download-cache lease. Cleanup runs
    /// only after the backend's entire transaction, including post-processing.
    async fn install(&self, ctx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let session = crate::cache::downloads::Session::begin(ctx.ctx).await?;
        let result = self.install_inner(ctx, tv).await;
        if result.is_ok() {
            let identity = self.dynamic_install_identity(ctx.ctx, tv)?;
            let locator = identity
                .map(|identity| crate::dirs::InstallLocator::new(&ctx.ctx.dirs, identity))
                .transpose()?;
            let root = locator
                .as_ref()
                .map(|locator| locator.install_root().to_path_buf())
                .unwrap_or_else(|| ctx.ctx.dirs.install_path(self.id(), &tv.version));
            let paths = crate::pipeline::artifact_receipt_at(&root)
                .map(|receipt| match locator.as_ref() {
                    Some(locator) => crate::pipeline::dynamic_artifact_cache_path(
                        &ctx.ctx.dirs,
                        locator,
                        &receipt.file_name,
                    ),
                    None => crate::pipeline::artifact_cache_path(
                        &ctx.ctx.dirs,
                        self.id(),
                        &tv.version,
                        &receipt.file_name,
                    ),
                })
                .transpose()?
                .into_iter()
                .collect::<Vec<_>>();
            session.finish(ctx.ctx, &paths);
        }
        result
    }

    #[cfg(feature = "install")]
    /// Backend-specific install transaction; call `install` to apply policy.
    async fn install_inner(&self, ctx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()>;

    /// Check request policy before an install can be satisfied from disk
    /// without running the backend's version resolver.
    #[cfg(feature = "install")]
    fn validate_install_reuse(&self, _ctx: &Ctx, _req: &ToolRequest) -> Result<()> {
        Ok(())
    }

    /// Take the tool versions this backend installed on its own behalf during
    /// the most recent [`Backend::install`], clearing the record.
    ///
    /// A backend that honours a package's declared dependencies installs tools
    /// the caller never named. Those still need shims, so the backend has to be
    /// able to report them; otherwise the dependency lands on disk and appears
    /// in `osdk list` while none of its commands are runnable until the user
    /// happens to run `osdk reshim`.
    fn take_side_installed(&self) -> Vec<ToolVersion> {
        Vec::new()
    }

    /// Apply idempotent post-install actions to an already installed version.
    fn ensure_post_install(&self, _ctx: &Ctx, _tv: &ToolVersion) -> Result<()> {
        Ok(())
    }

    #[cfg(feature = "install")]
    /// Remove an installed version. Default removes the install dir.
    async fn uninstall(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        let dir = ctx.dirs.install_path(self.id(), &tv.version);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        }
        Ok(())
    }

    /// List locally installed versions (dirs with a complete marker).
    fn list_installed(&self, ctx: &Ctx) -> Result<Vec<String>> {
        let base = ctx
            .dirs
            .installs
            .join(crate::dirs::sanitize_tool_id(self.id()));
        let mut out = Vec::new();
        if base.exists() {
            for entry in std::fs::read_dir(&base).map_err(|e| Error::io(&base, e))? {
                let entry = entry.map_err(|e| Error::io(&base, e))?;
                if !entry.path().is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                if entry.path().join(".osdk-complete").is_file() {
                    out.push(crate::dirs::decode_version_component(&name));
                }
            }
        }
        crate::version::sort_installed_versions(&mut out);
        Ok(out)
    }

    /// Directories to add to PATH for an installed version (its `bin/` dirs).
    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>>;

    /// Environment variables to export when this version is active
    /// (e.g. GOROOT, JAVA_HOME).
    fn exec_env(&self, _ctx: &Ctx, _tv: &ToolVersion) -> Result<BTreeMap<String, String>> {
        Ok(BTreeMap::new())
    }

    /// Executable names known without inspecting a particular installation.
    /// A leftover shim can use these to identify its backend after uninstall.
    /// Commands discovered only in a release still require an installed copy.
    fn declared_bin_names(&self) -> Vec<String> {
        Vec::new()
    }

    /// Executable names this version exposes (used to generate shims).
    fn bin_names(&self, _ctx: &Ctx, _tv: &ToolVersion) -> Result<Vec<String>> {
        Ok(self.declared_bin_names())
    }

    /// Exact identity selected for a dynamic install. `None` retains inventory
    /// discovery for backends whose artifact identity is learned at install.
    fn dynamic_install_identity(
        &self,
        _ctx: &Ctx,
        _tv: &ToolVersion,
    ) -> Result<Option<crate::tool::InstallIdentity>> {
        Ok(None)
    }

    /// Validate provider-specific evidence after shared inventory validation.
    fn validate_dynamic_install(
        &self,
        _ctx: &Ctx,
        _tv: &ToolVersion,
        _install_root: &std::path::Path,
        _identity: &crate::tool::InstallIdentity,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Idiomatic version files this backend understands (e.g. `.nvmrc`).
    fn idiomatic_files(&self) -> &[&str] {
        &[]
    }
}

/// Convenience: read the executable basenames present in a set of bin dirs.
pub fn bin_names_in_dirs(dirs: &[PathBuf]) -> Vec<String> {
    use std::collections::BTreeSet;
    let mut names = BTreeSet::new();
    for dir in dirs {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if is_published_command_file(&path) {
                    if let Some(stem) = exe_stem(&path) {
                        names.insert(stem);
                    }
                }
            }
        }
    }
    names.into_iter().collect()
}

/// Whether a concrete file found under a bin directory is a published command.
///
/// One predicate for every caller that has a real path: the directory scan, a
/// backend's ownership capture and anything else deciding what to publish must
/// not disagree about what counts as a command. Judging a *name* without a file
/// (a package manifest of paths) is a different question; see
/// [`has_executable_extension`].
pub(crate) fn is_published_command_file(path: &std::path::Path) -> bool {
    !looks_like_library(path) && is_executable(path)
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

fn looks_like_library(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".so")
        || lower.contains(".so.")
        || lower.ends_with(".dylib")
        || lower.ends_with(".dll")
        || lower.ends_with(".a")
        || lower.ends_with(".lib")
}

#[cfg(windows)]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file() && has_executable_extension(path)
}

/// Whether a Windows file name carries an executable extension.
///
/// Split out from [`is_executable`] so callers that judge a name without a file
/// on disk -- a package's own manifest of installed paths, for instance -- apply
/// the same rule as a directory scan instead of a second opinion that can drift
/// from it.
#[cfg(windows)]
pub(crate) fn has_executable_extension(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("exe") | Some("cmd") | Some("bat")
    )
}

/// Basename without the platform executable extension.
pub(crate) fn exe_stem(path: &std::path::Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        for ext in [".exe", ".cmd", ".bat"] {
            if name.to_ascii_lowercase().ends_with(ext) {
                return Some(name[..name.len() - ext.len()].to_string());
            }
        }
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::{ToolRequest, VersionSpec};

    struct MockBackend;

    #[async_trait]
    impl Backend for MockBackend {
        fn id(&self) -> &str {
            "mock"
        }
        fn default_sources(&self) -> Vec<Source> {
            vec![]
        }
        fn probe_url(&self, _ctx: &Ctx, _s: &Source) -> Option<String> {
            None
        }
        async fn list_remote_versions(&self, _ctx: &Ctx) -> Result<Vec<VersionInfo>> {
            Ok(vec![VersionInfo::stable("1.2.3")])
        }
        async fn install_inner(&self, _ctx: &InstallCtx<'_>, _tv: &ToolVersion) -> Result<()> {
            Ok(())
        }
        fn bin_paths(&self, _ctx: &Ctx, _tv: &ToolVersion) -> Result<Vec<PathBuf>> {
            Ok(vec![])
        }
        fn bin_names(&self, _ctx: &Ctx, _tv: &ToolVersion) -> Result<Vec<String>> {
            Ok(vec![])
        }
    }

    // Regression: the default resolve_version must carry request options into
    // the resolved ToolVersion for EXACT specs too (rust profile, java
    // distribution, python tag). Previously the exact-version early return
    // dropped them.
    #[tokio::test]
    async fn exact_resolve_preserves_options() {
        let mut req = ToolRequest {
            backend: "mock".into(),
            spec: VersionSpec::Exact("1.2.3".into()),
            options: Default::default(),
        };
        req.options.insert("tag".into(), "20240224".into());

        // Build a minimal Ctx; list_remote_versions isn't hit for exact specs.
        let dirs = crate::dirs::Dirs::resolve_from(|k| match k {
            "OSDK_DATA_DIR" => Some("/tmp/osdk-mock/data".into()),
            "OSDK_CACHE_DIR" => Some("/tmp/osdk-mock/cache".into()),
            "OSDK_CONFIG_DIR" => Some("/tmp/osdk-mock/cfg".into()),
            _ => None,
        })
        .unwrap();
        let ctx = Ctx {
            dirs,
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new("/tmp/osdk-mock/store")),
            show_progress: false,
        };
        let tv = MockBackend.resolve_version(&ctx, &req).await.unwrap();
        assert_eq!(tv.version, "1.2.3");
        assert_eq!(tv.options.get("tag").map(|s| s.as_str()), Some("20240224"));
    }

    #[test]
    fn executable_library_names_are_not_published_as_commands() {
        for library in [
            "libpypy3.11-c.so",
            "libpython3.14.so.1.0",
            "libpython3.14.dylib",
            "python314.dll",
            "libpython3.14.a",
            "python314.lib",
        ] {
            assert!(
                looks_like_library(std::path::Path::new(library)),
                "{library}"
            );
        }
        for command in ["python3.11", "pip3.11", "uv", "tool.debug"] {
            assert!(
                !looks_like_library(std::path::Path::new(command)),
                "{command}"
            );
        }
    }

    #[test]
    fn list_installed_decodes_encoded_versions_and_preserves_legacy_names() {
        let temporary = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temporary.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temporary.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temporary.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        for version in ["1.2.3", "release/2026", "Release-2026"] {
            let install = dirs.install_path("mock", version);
            std::fs::create_dir_all(&install).unwrap();
            std::fs::write(install.join(".osdk-complete"), b"").unwrap();
        }
        let legacy = dirs.installs.join("mock").join("release%2F2026");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join(".osdk-complete"), b"").unwrap();
        let ctx = Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };

        assert_eq!(
            MockBackend.list_installed(&ctx).unwrap(),
            vec!["1.2.3", "Release-2026", "release%2F2026", "release/2026"]
        );

        // Ascending by version, not lexically: selection takes the last match,
        // and lexically 20.9.0 sorted after 20.20.2.
        for version in ["20.9.0", "20.20.2", "20.10.0"] {
            let install = dirs.install_path("mock", version);
            std::fs::create_dir_all(&install).unwrap();
            std::fs::write(install.join(".osdk-complete"), b"").unwrap();
        }
        let installed = MockBackend.list_installed(&ctx).unwrap();
        let numeric: Vec<_> = installed.iter().filter(|v| v.starts_with("20.")).collect();
        assert_eq!(numeric, ["20.9.0", "20.10.0", "20.20.2"]);
    }
}
