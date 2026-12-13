//! Deno backend: installs the official platform package published to npm. This
//! provides a complete version index without the GitHub Releases API and
//! verifies each tarball with npm SRI.

use std::path::PathBuf;

use async_trait::async_trait;

use crate::backend::{Backend, Ctx, InstallCtx};
use crate::error::{Error, Result};
use crate::pipeline::{self, ArchiveKind, InstallPlan, PipelineCtx};
use crate::platform::{Arch, Libc, Os};
use crate::source::Source;
use crate::version::{ToolRequest, ToolVersion, VersionInfo};

pub struct DenoBackend;

const CACHE_ENV: &[(&str, &str)] = &[("DENO_DIR", "deno")];

impl DenoBackend {
    fn platform_package(ctx: &Ctx) -> Option<&'static str> {
        Some(
            match (ctx.platform.os, ctx.platform.arch, ctx.platform.libc) {
                (Os::Linux, Arch::X64, Libc::Glibc) => "@deno/linux-x64-glibc",
                (Os::Linux, Arch::Arm64, Libc::Glibc) => "@deno/linux-arm64-glibc",
                (Os::Macos, Arch::X64, _) => "@deno/darwin-x64",
                (Os::Macos, Arch::Arm64, _) => "@deno/darwin-arm64",
                (Os::Windows, Arch::X64, _) => "@deno/win32-x64",
                (Os::Windows, Arch::Arm64, _) => "@deno/win32-arm64",
                _ => return None,
            },
        )
    }
}

#[async_trait]
impl Backend for DenoBackend {
    fn id(&self) -> &str {
        "deno"
    }

    fn default_sources(&self) -> Vec<Source> {
        vec![
            Source::mirror("npmmirror", "https://registry.npmmirror.com/", 5)
                .with_index("https://registry.npmmirror.com/deno"),
            Source::official("npm", "https://registry.npmjs.org/")
                .with_index("https://registry.npmjs.org/deno"),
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
                file_name: format!("deno-{}.tgz", tv.version),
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

        // The extracted `deno` needs the executable bit (zip may not preserve it).
        ensure_executable(
            &ctx.dirs.install_path(self.id(), &tv.version),
            ctx.platform.os,
        );
        Ok(())
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        // The binary sits at the install root (zip has no bin/ dir).
        Ok(vec![ctx.dirs.install_path(self.id(), &tv.version)])
    }

    fn exec_env(
        &self,
        ctx: &Ctx,
        _tv: &ToolVersion,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let force = ctx.config.settings.effective_override_env(self.id());
        let mut env = crate::cache::manager_exec_env(&ctx.dirs.cache, CACHE_ENV, force);
        // Redirect the deno install root so bins from `deno install` land under
        // DENO_INSTALL_ROOT/bin in osdk-controlled space; DENO_DIR stays a
        // disposable cache.
        env.insert(
            "DENO_INSTALL_ROOT".to_string(),
            ctx.dirs.deno_global_root().display().to_string(),
        );
        Ok(env)
    }

    fn declared_bin_names(&self) -> Vec<String> {
        vec!["deno".into()]
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        let paths = self.bin_paths(ctx, tv)?;
        let discovered = crate::backend::bin_names_in_dirs(&paths);
        if discovered.is_empty() {
            Ok(self.declared_bin_names())
        } else {
            Ok(discovered)
        }
    }

    fn idiomatic_files(&self) -> &[&str] {
        &[".dvmrc"]
    }
}

/// Give the extracted `deno` binary the executable bit on Unix.
fn ensure_executable(install_dir: &std::path::Path, os: Os) {
    if os == Os::Windows {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = install_dir.join("deno");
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
        assert_eq!(
            DenoBackend::platform_package(&ctx(Platform {
                os: Os::Linux,
                arch: Arch::X64,
                libc: Libc::Glibc,
            })),
            Some("@deno/linux-x64-glibc")
        );
        assert_eq!(
            DenoBackend::platform_package(&ctx(Platform {
                os: Os::Linux,
                arch: Arch::X64,
                libc: Libc::Musl,
            })),
            None
        );
    }

    #[test]
    fn uses_shared_deno_cache_without_overriding_user_value() {
        let ctx = ctx(Platform {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Glibc,
        });
        let managed = crate::cache::manager_env(&ctx.dirs.cache, CACHE_ENV, false, |_| None);
        assert_eq!(
            PathBuf::from(managed.get("DENO_DIR").unwrap()),
            ctx.dirs.cache.join("pkg/deno")
        );

        let user = crate::cache::manager_env(&ctx.dirs.cache, CACHE_ENV, false, |key| {
            (key == "DENO_DIR").then(|| "/custom/deno".into())
        });
        assert!(!user.contains_key("DENO_DIR"));
    }

    #[test]
    fn redirects_global_install_root() {
        let ctx = ctx(Platform {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Glibc,
        });
        let tv = ToolVersion::new(DenoBackend.id(), "1.0.0");
        let env = DenoBackend.exec_env(&ctx, &tv).unwrap();
        assert_eq!(
            PathBuf::from(env.get("DENO_INSTALL_ROOT").unwrap().clone()),
            ctx.dirs.deno_global_root()
        );
    }

    fn ctx(platform: Platform) -> Ctx {
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some("/tmp/osdk-deno-test/data".into()),
            "OSDK_CACHE_DIR" => Some("/tmp/osdk-deno-test/cache".into()),
            "OSDK_CONFIG_DIR" => Some("/tmp/osdk-deno-test/config".into()),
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
