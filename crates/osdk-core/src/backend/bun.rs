//! Bun backend: installs the official platform package published to npm. This
//! avoids the GitHub Releases API and verifies the tarball with npm SRI.

use std::path::PathBuf;

use async_trait::async_trait;

use crate::backend::{Backend, Ctx, InstallCtx};
use crate::error::{Error, Result};
use crate::pipeline::{self, ArchiveKind, InstallPlan, PipelineCtx};
use crate::platform::{Arch, Libc, Os};
use crate::source::Source;
use crate::version::{ToolRequest, ToolVersion, VersionInfo};

pub struct BunBackend;

const CACHE_ENV: &[(&str, &str)] = &[("BUN_INSTALL_CACHE_DIR", "bun")];

impl BunBackend {
    fn platform_package(ctx: &Ctx) -> Option<&'static str> {
        Some(
            match (ctx.platform.os, ctx.platform.arch, ctx.platform.libc) {
                (Os::Linux, Arch::X64, Libc::Musl) => "@oven/bun-linux-x64-musl",
                (Os::Linux, Arch::Arm64, Libc::Musl) => "@oven/bun-linux-aarch64-musl",
                (Os::Linux, Arch::X64, _) => "@oven/bun-linux-x64",
                (Os::Linux, Arch::Arm64, _) => "@oven/bun-linux-aarch64",
                (Os::Macos, Arch::X64, _) => "@oven/bun-darwin-x64",
                (Os::Macos, Arch::Arm64, _) => "@oven/bun-darwin-aarch64",
                (Os::Windows, Arch::X64, _) => "@oven/bun-windows-x64",
                (Os::Windows, Arch::Arm64, _) => "@oven/bun-windows-aarch64",
                _ => return None,
            },
        )
    }
}

#[async_trait]
impl Backend for BunBackend {
    fn id(&self) -> &str {
        "bun"
    }

    fn default_sources(&self) -> Vec<Source> {
        vec![
            Source::mirror("npmmirror", "https://registry.npmmirror.com/", 5)
                .with_index("https://registry.npmmirror.com/bun"),
            Source::official("npm", "https://registry.npmjs.org/")
                .with_index("https://registry.npmjs.org/bun"),
        ]
    }

    fn probe_url(&self, _ctx: &Ctx, source: &Source) -> Option<String> {
        source.index_url.clone()
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let package = Self::platform_package(ctx).ok_or_else(|| Error::UnsupportedPlatform {
            os: format!("{:?}", ctx.platform.os),
            arch: format!("{:?}", ctx.platform.arch),
        })?;
        let packument = crate::npm::packument(ctx, &sources, package).await?;
        Ok(packument
            .versions
            .into_iter()
            .map(|version| VersionInfo {
                stable: semver::Version::parse(&version)
                    .map(|version| version.pre.is_empty())
                    .unwrap_or(false),
                version,
                lts: None,
            })
            .collect())
    }

    #[cfg(feature = "install")]
    async fn resolve_version(&self, ctx: &Ctx, request: &ToolRequest) -> Result<ToolVersion> {
        let package = Self::platform_package(ctx).ok_or_else(|| Error::UnsupportedPlatform {
            os: format!("{:?}", ctx.platform.os),
            arch: format!("{:?}", ctx.platform.arch),
        })?;
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        crate::npm::resolve_package_version(ctx, &sources, package, self.id(), request).await
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ictx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let ctx = ictx.ctx;
        let plan = if let Some(plan) = pipeline::locked_install_plan(self.id(), tv, true)? {
            plan
        } else {
            let package =
                Self::platform_package(ctx).ok_or_else(|| Error::UnsupportedPlatform {
                    os: format!("{:?}", ctx.platform.os),
                    arch: format!("{:?}", ctx.platform.arch),
                })?;
            let sources = crate::source::select::ranked_source_list(ctx, self).await?;
            let dist = crate::npm::resolve_dist(ctx, &sources, package, &tv.version).await?;
            InstallPlan {
                tool: self.id().to_string(),
                version: tv.version.clone(),
                urls: dist.urls,
                file_name: format!("bun-{}.tgz", tv.version),
                kind: ArchiveKind::TarGz,
                checksum: dist.checksum,
                strip_root: true,
                subdir: None,
            }
        };
        let pctx = PipelineCtx {
            client: &ctx.client,
            dirs: &ctx.dirs,
            cas: &ctx.cas,
            link_mode: ctx.config.settings.link_mode,
            show_progress: ctx.show_progress,
            offline: ctx.config.settings.offline,
            require_checksums: ctx.config.settings.require_checksums,
        };
        pipeline::run(&plan, &pctx).await?;
        ensure_executable(
            &ctx.dirs.install_path(self.id(), &tv.version),
            ctx.platform.os,
        );
        Ok(())
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        Ok(vec![ctx
            .dirs
            .install_path(self.id(), &tv.version)
            .join("bin")])
    }

    fn exec_env(
        &self,
        ctx: &Ctx,
        _tv: &ToolVersion,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let force = ctx.config.settings.effective_override_env(self.id());
        let mut env = crate::cache::manager_exec_env(&ctx.dirs.cache, CACHE_ENV, force);
        // Redirect the bun install home so `bun add -g` writes global bins to
        // BUN_INSTALL/bin under osdk control. The bun executable is launched by
        // absolute path, so this only locates global packages, not bun itself.
        env.insert(
            "BUN_INSTALL".to_string(),
            ctx.dirs.bun_global_home().display().to_string(),
        );
        Ok(env)
    }

    fn declared_bin_names(&self) -> Vec<String> {
        vec!["bun".into(), "bunx".into()]
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        let paths = self.bin_paths(ctx, tv)?;
        Ok(exposed_bin_names(crate::backend::bin_names_in_dirs(&paths)))
    }

    fn idiomatic_files(&self) -> &[&str] {
        &[".bun-version"]
    }
}

fn exposed_bin_names(discovered: Vec<String>) -> Vec<String> {
    let mut names = discovered
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    names.extend(BunBackend.declared_bin_names());
    names.into_iter().collect()
}

fn ensure_executable(install_dir: &std::path::Path, os: Os) {
    if os == Os::Windows {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = install_dir.join("bin/bun");
        if let Ok(meta) = std::fs::metadata(&bin) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(&bin, perms);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = install_dir;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Platform;

    #[test]
    fn maps_platform_packages() {
        let linux = CtxPlatform {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Glibc,
        };
        let musl = CtxPlatform {
            libc: Libc::Musl,
            ..linux
        };
        assert_eq!(
            BunBackend::platform_package(&ctx(linux)),
            Some("@oven/bun-linux-x64")
        );
        assert_eq!(
            BunBackend::platform_package(&ctx(musl)),
            Some("@oven/bun-linux-x64-musl")
        );
    }

    #[test]
    fn uses_shared_bun_package_cache_without_overriding_user_value() {
        let ctx = ctx(Platform {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Glibc,
        });
        let managed = crate::cache::manager_env(&ctx.dirs.cache, CACHE_ENV, false, |_| None);
        assert_eq!(
            PathBuf::from(managed.get("BUN_INSTALL_CACHE_DIR").unwrap()),
            ctx.dirs.cache.join("pkg/bun")
        );

        let user = crate::cache::manager_env(&ctx.dirs.cache, CACHE_ENV, false, |key| {
            (key == "BUN_INSTALL_CACHE_DIR").then(|| "/custom/bun-cache".into())
        });
        assert!(!user.contains_key("BUN_INSTALL_CACHE_DIR"));
    }

    #[test]
    fn redirects_global_install_home() {
        let ctx = ctx(Platform {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Glibc,
        });
        let tv = ToolVersion::new(BunBackend.id(), "1.0.0");
        let env = BunBackend.exec_env(&ctx, &tv).unwrap();
        assert_eq!(
            PathBuf::from(env.get("BUN_INSTALL").unwrap().clone()),
            ctx.dirs.bun_global_home()
        );
    }

    #[test]
    fn exposes_bunx_as_a_routing_alias() {
        assert_eq!(
            exposed_bin_names(vec!["bun".into()]),
            vec!["bun".to_string(), "bunx".to_string()]
        );
    }

    type CtxPlatform = Platform;

    fn ctx(platform: Platform) -> Ctx {
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some("/tmp/osdk-bun-test/data".into()),
            "OSDK_CACHE_DIR" => Some("/tmp/osdk-bun-test/cache".into()),
            "OSDK_CONFIG_DIR" => Some("/tmp/osdk-bun-test/config".into()),
            _ => None,
        })
        .unwrap();
        Ctx {
            dirs: dirs.clone(),
            platform,
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store)),
            show_progress: false,
        }
    }
}
