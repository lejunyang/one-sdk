//! Node.js backend: downloads official prebuilt archives (or from a mirror),
//! verified against `SHASUMS256.txt`. This is the reference archive-based
//! backend proving the whole M2 stack.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use serde::Deserialize;

use crate::backend::{Backend, Ctx, InstallCtx};
use crate::error::Result;
use crate::http;
use crate::pipeline::{self, ArchiveKind, Checksum, HashAlgo, InstallPlan, PipelineCtx};
use crate::platform::{Arch, Os};
use crate::source::Source;
use crate::version::{
    select_version_with_prerelease, ToolRequest, ToolVersion, VersionInfo, VersionSpec,
};

pub struct NodeBackend;

#[derive(Debug, Deserialize)]
struct NodeRelease {
    version: String, // e.g. "v20.11.1"
    #[serde(default)]
    files: Vec<String>,
    /// LTS is either `false` or a codename string.
    #[serde(default)]
    lts: LtsField,
}

#[derive(Debug, Default)]
enum LtsField {
    #[default]
    No,
    Named(String),
}

impl<'de> Deserialize<'de> for LtsField {
    fn deserialize<D>(d: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = serde_json::Value::deserialize(d)?;
        match v {
            serde_json::Value::String(s) => Ok(LtsField::Named(s)),
            _ => Ok(LtsField::No),
        }
    }
}

impl NodeBackend {
    fn merge_releases(
        merged: &mut BTreeMap<String, Option<String>>,
        releases: Vec<NodeRelease>,
        platform_token: &str,
    ) {
        for release in releases {
            if !(release.files.is_empty()
                || release.files.iter().any(|file| file == platform_token))
            {
                continue;
            }
            let version = release.version.trim_start_matches('v').to_string();
            if version.is_empty() {
                continue;
            }
            let lts = match release.lts {
                LtsField::Named(name) => Some(name.to_lowercase()),
                LtsField::No => None,
            };
            // Sources are ranked best-first, so duplicate versions retain the
            // preferred source's metadata.
            merged.entry(version).or_insert(lts);
        }
    }

    /// Turn the merged index into ascending (oldest-first) candidates.
    ///
    /// The official index lists pre-releases next to GA lines (it published
    /// `v27.0.0-alpha.0.0.0` above `v26.13.0`), so stability has to be read from
    /// the version itself: marking everything stable made `latest` resolve to
    /// an alpha and left the prerelease policy nothing to filter.
    fn versions_from_merged(merged: BTreeMap<String, Option<String>>) -> Vec<VersionInfo> {
        let mut out: Vec<VersionInfo> = merged
            .into_iter()
            .map(|(version, lts)| VersionInfo {
                stable: !version.contains('-'),
                version,
                lts,
            })
            .collect();
        out.sort_by(|a, b| crate::backend::python::cmp_versions(&a.version, &b.version));
        out
    }

    /// The node file token for the current platform, e.g. `linux-x64`,
    /// `osx-arm64-tar`, `win-x64-zip`.
    fn target_arch(ctx: &Ctx, options: &BTreeMap<String, String>) -> Result<Arch> {
        let Some(value) = options.get("arch") else {
            return Ok(ctx.platform.arch);
        };
        Arch::parse_node(value).ok_or_else(|| {
            crate::error::Error::config(format!(
                "unsupported Node architecture `{value}` (expected x64|arm64|x86|arm)"
            ))
        })
    }

    fn file_token(ctx: &Ctx, arch: Arch) -> String {
        let arch = arch.node_token();
        match ctx.platform.os {
            Os::Linux => format!("linux-{arch}"),
            Os::Macos => format!("osx-{arch}-tar"),
            Os::Windows => format!("win-{arch}-zip"),
        }
    }

    /// The archive filename + kind for a version on the current platform.
    fn archive_for(ctx: &Ctx, arch: Arch, version: &str) -> (String, ArchiveKind) {
        let os = ctx.platform.os.node_token();
        let arch = arch.node_token();
        match ctx.platform.os {
            Os::Windows => (format!("node-v{version}-{os}-{arch}.zip"), ArchiveKind::Zip),
            _ => (
                format!("node-v{version}-{os}-{arch}.tar.gz"),
                ArchiveKind::TarGz,
            ),
        }
    }

    fn corepack_enabled(ctx: &Ctx, tv: &ToolVersion) -> Result<bool> {
        match tv.options.get("corepack").map(String::as_str) {
            Some("true" | "1" | "yes" | "on") => Ok(true),
            Some("false" | "0" | "no" | "off") => Ok(false),
            Some(value) => Err(crate::error::Error::config(format!(
                "invalid Node corepack option `{value}` (expected true|false)"
            ))),
            None => Ok(ctx.config.settings.node_corepack()),
        }
    }

    fn enable_corepack(ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        if !Self::corepack_enabled(ctx, tv)? {
            return Ok(());
        }
        let bin_dir = match ctx.platform.os {
            Os::Windows => ctx.dirs.install_path("node", &tv.version),
            _ => ctx.dirs.install_path("node", &tv.version).join("bin"),
        };
        let executable = match ctx.platform.os {
            Os::Windows => bin_dir.join("corepack.cmd"),
            _ => bin_dir.join("corepack"),
        };
        if !executable.is_file() {
            return Err(crate::error::Error::other(format!(
                "Node {} does not include Corepack at {}",
                tv.version,
                executable.display()
            )));
        }
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin_dir.clone()];
        paths.extend(std::env::split_paths(&inherited));
        let mut env = BTreeMap::new();
        env.insert(
            "PATH".into(),
            std::env::join_paths(paths)
                .map_err(|error| crate::error::Error::other(error.to_string()))?
                .to_string_lossy()
                .into_owned(),
        );
        let install_directory = bin_dir.display().to_string();
        match ctx.platform.os {
            Os::Windows => {
                let script = executable.display().to_string();
                crate::process::run(
                    "cmd",
                    &[
                        "/D",
                        "/S",
                        "/C",
                        &script,
                        "enable",
                        "--install-directory",
                        &install_directory,
                    ],
                    &env,
                    Some(&bin_dir),
                )
            }
            _ => crate::process::run(
                &executable.display().to_string(),
                &["enable", "--install-directory", &install_directory],
                &env,
                Some(&bin_dir),
            ),
        }
    }

    // Check only a freshly materialized tree, under the version lock and
    // before the receipt or completion marker is published. Never run Node
    // to probe an archive, even if the caller requested Corepack setup.
    #[cfg(feature = "install")]
    fn validate_command(
        root: &std::path::Path,
        manifest: &mut crate::store::manifest::Manifest,
    ) -> Result<()> {
        let command = if cfg!(windows) {
            "node.exe"
        } else {
            "bin/node"
        };
        let path = root.join(command);
        let executable = super::is_published_command_file(&path);
        // The general command scan accepts any execute bit. Unix checks the
        // calling user's access to this exact path (including a CAS link).
        #[cfg(unix)]
        let executable = executable && which::which(&path).is_ok();
        if executable && path.metadata().is_ok_and(|m| m.len() > 0) {
            return Ok(());
        }
        Err(crate::error::Error::other(crate::t!(
            "err.node_archive_command",
            version = manifest.version,
            command = command
        )))
    }

    fn complete_install(ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        if let Err(error) = NodeBackend.ensure_post_install(ctx, tv) {
            let install = ctx.dirs.install_path("node", &tv.version);
            let _ = std::fs::remove_dir_all(install);
            return Err(error);
        }
        Ok(())
    }

    /// Repair the bundled npm defaults without running Corepack or moving any
    /// global packages. Used by reshim to upgrade existing installations too.
    pub fn ensure_npm_prefix(ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        let root = ctx.dirs.install_path("node", &tv.version);
        let npm_root = root.join(if ctx.platform.os == Os::Windows {
            "node_modules/npm"
        } else {
            "lib/node_modules/npm"
        });
        crate::backend::npm_cli::configure_global_prefix(ctx, &root, &npm_root)
    }
}

#[async_trait]
impl Backend for NodeBackend {
    fn id(&self) -> &str {
        "node"
    }

    fn aliases(&self) -> &[&str] {
        &["nodejs"]
    }

    fn default_sources(&self) -> Vec<Source> {
        vec![
            Source::official("official", "https://nodejs.org/dist/")
                .with_index("https://nodejs.org/dist/index.json"),
            Source::mirror("npmmirror", "https://npmmirror.com/mirrors/node/", 10)
                .with_index("https://npmmirror.com/mirrors/node/index.json"),
            Source::mirror(
                "tuna",
                "https://mirrors.tuna.tsinghua.edu.cn/nodejs-release/",
                20,
            )
            .with_index("https://mirrors.tuna.tsinghua.edu.cn/nodejs-release/index.json"),
            Source::mirror("ustc", "https://mirrors.ustc.edu.cn/node/", 30)
                .with_index("https://mirrors.ustc.edu.cn/node/index.json"),
        ]
    }

    fn probe_url(&self, _ctx: &Ctx, source: &Source) -> Option<String> {
        // index.json is a good representative object (~300KB).
        source.index_url.clone()
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        // Only offer releases that ship an asset for the current platform.
        let token = Self::file_token(ctx, ctx.platform.arch);

        // Union versions across all reachable sources: mirrors can be stale and
        // lag the official index, so merging avoids a fast-but-stale mirror
        // hiding a version another source already has.
        use std::collections::BTreeMap;
        let mut merged: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut any_ok = false;
        let mut last_err: Option<crate::error::Error> = None;
        for source in &sources {
            let index_url = source
                .index_url
                .clone()
                .unwrap_or_else(|| http::join_url(&source.download_url, "index.json"));
            let releases: Vec<NodeRelease> = match http::get_cached_source_json(
                ctx, source, &index_url,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(source = %source.id, "{}", crate::i18n::trf("log.index_fetch_failover", &[("err", &e.to_string())]));
                    last_err = Some(e);
                    continue;
                }
            };
            any_ok = true;
            Self::merge_releases(&mut merged, releases, &token);
        }

        if !any_ok {
            return Err(
                last_err.unwrap_or_else(|| crate::error::Error::NoUsableSource {
                    tool: self.id().to_string(),
                    tried: sources.len(),
                }),
            );
        }

        Ok(Self::versions_from_merged(merged))
    }

    #[cfg(feature = "install")]
    async fn resolve_version(&self, ctx: &Ctx, req: &ToolRequest) -> Result<ToolVersion> {
        let target_arch = Self::target_arch(ctx, &req.options)?;
        let corepack = match req.options.get("corepack") {
            Some(value) => match value.as_str() {
                "true" | "1" | "yes" | "on" => true,
                "false" | "0" | "no" | "off" => false,
                _ => {
                    return Err(crate::error::Error::config(format!(
                        "invalid Node corepack option `{value}` (expected true|false)"
                    )))
                }
            },
            None => ctx.config.settings.node_corepack(),
        };
        if let VersionSpec::Exact(version) = &req.spec {
            let mut resolved = ToolVersion::new(self.id(), version);
            resolved.options = req.options.clone();
            resolved
                .options
                .insert("arch".into(), target_arch.node_token().into());
            resolved
                .options
                .insert("corepack".into(), corepack.to_string());
            return Ok(resolved);
        }
        let target_ctx = Ctx {
            dirs: ctx.dirs.clone(),
            platform: crate::platform::Platform {
                arch: target_arch,
                ..ctx.platform
            },
            config: ctx.config.clone(),
            client: ctx.client.clone(),
            cas: ctx.cas.clone(),
            show_progress: ctx.show_progress,
        };
        let versions = self.list_remote_versions(&target_ctx).await?;
        let chosen =
            select_version_with_prerelease(&req.spec, &versions, ctx.config.settings.prerelease)
                .ok_or_else(|| crate::error::Error::VersionResolve {
                    tool: self.id().to_string(),
                    spec: req.spec.to_string(),
                    // The list holds only releases with a `target_arch` asset.
                    hint: Some(format!(
                        "{} (among {} releases)",
                        crate::version::no_match_hint(
                            &req.spec,
                            &versions,
                            ctx.config.settings.prerelease
                        ),
                        target_arch.node_token()
                    )),
                })?;
        let mut resolved = ToolVersion::new(self.id(), &chosen.version);
        resolved.options = req.options.clone();
        resolved
            .options
            .insert("arch".into(), target_arch.node_token().into());
        resolved
            .options
            .insert("corepack".into(), corepack.to_string());
        Ok(resolved)
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ictx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let ctx = ictx.ctx;
        let target_arch = Self::target_arch(ctx, &tv.options)?;
        if target_arch != ctx.platform.arch {
            return Err(crate::error::Error::config(format!(
                "cannot execute Node {} artifacts on host {}; cross-architecture download-only mode is not available",
                target_arch.node_token(),
                ctx.platform.arch.node_token()
            )));
        }
        if let Some(plan) = pipeline::locked_install_plan(self.id(), tv, true)? {
            let pctx = PipelineCtx {
                client: &ctx.client,
                dirs: &ctx.dirs,
                cas: &ctx.cas,
                link_mode: ctx.config.settings.link_mode,
                show_progress: ctx.show_progress,
                offline: ctx.config.settings.offline,
                require_checksums: ctx.config.settings.require_checksums,
            };
            pipeline::run_with_finalizer(&plan, &pctx, Self::validate_command).await?;
            Self::complete_install(ctx, tv)?;
            return Ok(());
        }
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let version = &tv.version;
        let (file_name, kind) = Self::archive_for(ctx, target_arch, version);

        // Build a download URL from every candidate source (best-first) so the
        // pipeline can fail over: <base>/v<version>/<file_name>.
        let urls: Vec<String> = sources
            .iter()
            .map(|s| {
                let base = http::join_url(&s.download_url, &format!("v{version}"));
                http::join_url(&base, &file_name)
            })
            .collect();

        // Fetch SHASUMS256.txt for verification from the best source (fall back
        // through the others if needed).
        let mut checksum = None;
        for s in &sources {
            let base = http::join_url(&s.download_url, &format!("v{version}"));
            let shasums_url = http::join_url(&base, "SHASUMS256.txt");
            if let Ok(body) = http::get_cached_text(ctx, &shasums_url).await {
                if let Some(h) = pipeline::verify::find_shasum(&body, &file_name) {
                    checksum = Some(Checksum {
                        algo: HashAlgo::Sha256,
                        hex: h.to_string(),
                    });
                    break;
                }
            }
        }

        let plan = InstallPlan {
            tool: self.id().to_string(),
            version: version.clone(),
            urls,
            file_name,
            kind,
            checksum,
            strip_root: true,
            subdir: None,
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
        pipeline::run_with_finalizer(&plan, &pctx, Self::validate_command).await?;
        Self::complete_install(ctx, tv)?;
        Ok(())
    }

    fn ensure_post_install(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        Self::ensure_npm_prefix(ctx, tv)?;
        Self::enable_corepack(ctx, tv)
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        let root = ctx.dirs.install_path(self.id(), &tv.version);
        // Unix: bin/. Windows: binaries sit at the archive root.
        let dir = match ctx.platform.os {
            Os::Windows => root,
            _ => root.join("bin"),
        };
        Ok(vec![dir])
    }

    fn exec_env(&self, ctx: &Ctx, _tv: &ToolVersion) -> Result<BTreeMap<String, String>> {
        let force = ctx.config.settings.effective_override_env(self.id());
        let mut env =
            crate::cache::manager_exec_env(&ctx.dirs.cache, &[("npm_config_cache", "npm")], force);
        // Node bundles npm. When no standalone npm is selected the shim routes
        // `npm` here, so redirect global installs as well or they silently land
        // inside the Node directory (npm's default prefix).
        env.insert(
            "npm_config_prefix".into(),
            ctx.dirs.npm_global_prefix().display().to_string(),
        );
        Ok(env)
    }

    fn declared_bin_names(&self) -> Vec<String> {
        vec!["node".into(), "corepack".into()]
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        // Location is not ownership: legacy `npm -g` installs can leave any
        // third-party launcher beside node. Only the runtime and its actual
        // Corepack launcher belong to Node. Package managers are routed by
        // shim::routed_bin_names, and legacy globals have a migration workflow.
        let paths = self.bin_paths(ctx, tv)?;
        let published = self.declared_bin_names();
        let discovered = crate::backend::bin_names_in_dirs(&paths)
            .into_iter()
            .filter(|name| published.contains(name))
            .collect::<Vec<_>>();
        if discovered.is_empty() {
            // Fallback to the canonical set if the dir isn't populated yet.
            Ok(vec!["node".into()])
        } else {
            Ok(discovered)
        }
    }

    fn idiomatic_files(&self) -> &[&str] {
        &[".nvmrc", ".node-version"]
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::{Config, Settings, SourcesConfig};
    use crate::dirs::Dirs;
    use crate::platform::{Libc, Platform};
    use crate::store::Cas;

    fn test_ctx(root: &std::path::Path) -> Ctx {
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
            "OSDK_STORE_DIR" => Some(root.join("store").display().to_string()),
            "OSDK_INSTALL_DIR" => Some(root.join("installs").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        Ctx {
            cas: Arc::new(Cas::new(dirs.store.clone())),
            dirs,
            platform: Platform {
                os: Os::Linux,
                arch: Arch::X64,
                libc: Libc::Glibc,
            },
            config: Config {
                settings: Settings::default(),
                sources: SourcesConfig::default(),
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
    async fn resolution_records_effective_arch_and_corepack() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(temp.path());
        ctx.config.settings.set_node_corepack(true);
        let request = ToolRequest::parse("node@20.11.1").unwrap();
        let resolved = NodeBackend.resolve_version(&ctx, &request).await.unwrap();
        assert_eq!(resolved.options["arch"], "x64");
        assert_eq!(resolved.options["corepack"], "true");

        let mut cross = ToolRequest::parse("node@20.11.1").unwrap();
        cross.options.insert("arch".into(), "arm64".into());
        let resolved = NodeBackend.resolve_version(&ctx, &cross).await.unwrap();
        assert_eq!(resolved.options["arch"], "arm64");
        let error = NodeBackend
            .install(&InstallCtx { ctx: &ctx }, &resolved)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cross-architecture"));
    }

    #[test]
    fn later_indexes_fill_releases_missing_from_a_stale_mirror() {
        let release = |version: &str, lts: LtsField| NodeRelease {
            version: version.into(),
            files: vec!["linux-x64".into()],
            lts,
        };
        let mut merged = BTreeMap::new();
        NodeBackend::merge_releases(
            &mut merged,
            vec![release("v20.0.0", LtsField::Named("Iron".into()))],
            "linux-x64",
        );
        NodeBackend::merge_releases(
            &mut merged,
            vec![
                release("v20.0.0", LtsField::Named("different".into())),
                release("v22.0.0", LtsField::No),
            ],
            "linux-x64",
        );

        assert_eq!(merged.get("20.0.0"), Some(&Some("iron".into())));
        assert!(merged.contains_key("22.0.0"));
    }

    #[test]
    fn index_prereleases_are_not_stable_and_latest_skips_them() {
        use crate::config::PrereleasePolicy;
        // Shape of the real nodejs.org index: an alpha placeholder for the next
        // major sits above the newest GA release.
        let merged = BTreeMap::from([
            ("26.13.0".to_string(), Some("lithium".to_string())),
            ("27.0.0-alpha.0.0.0".to_string(), None),
        ]);
        let versions = NodeBackend::versions_from_merged(merged);
        let alpha = versions
            .iter()
            .find(|candidate| candidate.version == "27.0.0-alpha.0.0.0")
            .unwrap();
        assert!(!alpha.stable);

        let pick = |spec: VersionSpec, policy| {
            select_version_with_prerelease(&spec, &versions, policy)
                .map(|candidate| candidate.version.clone())
        };
        let default = PrereleasePolicy::default();
        assert_eq!(
            pick(VersionSpec::Latest, default).as_deref(),
            Some("26.13.0")
        );
        assert_eq!(pick(VersionSpec::parse("27"), default), None);
        assert_eq!(
            pick(VersionSpec::parse("27.0.0-alpha.0.0.0"), default).as_deref(),
            Some("27.0.0-alpha.0.0.0")
        );
        assert_eq!(
            pick(VersionSpec::Latest, PrereleasePolicy::Allow).as_deref(),
            Some("27.0.0-alpha.0.0.0")
        );
    }

    #[test]
    fn native_npm_defaults_are_shared_across_nodes_and_standalone_npm() {
        let temp = tempfile::tempdir().unwrap();
        for os in [Os::Linux, Os::Windows] {
            let mut ctx = test_ctx(&temp.path().join(os.node_token()));
            ctx.platform.os = os;
            let expected =
                serde_json::to_string(&ctx.dirs.npm_global_prefix().to_string_lossy()).unwrap();
            for version in ["20.0.0", "22.0.0"] {
                let root = ctx.dirs.install_path("node", version);
                let npm = root.join(if os == Os::Windows {
                    "node_modules/npm"
                } else {
                    "lib/node_modules/npm"
                });
                std::fs::create_dir_all(&npm).unwrap();
                let config = npm.join("npmrc");
                let original = "prefix=${APPDATA}/npm\nregistry=https://registry.example/\n";
                std::fs::write(&config, original).unwrap();
                // Materialized files may share an inode with the CAS. Never
                // rewrite the archive's defaults through that hard link.
                let cas_copy = root.join("original-npmrc");
                std::fs::hard_link(&config, &cas_copy).unwrap();
                let tv = ToolVersion::new("node", version);
                NodeBackend.ensure_post_install(&ctx, &tv).unwrap();
                let text = std::fs::read_to_string(&config).unwrap();
                assert!(text.contains(&format!("prefix={expected}")), "{text}");
                assert!(text.contains("registry=https://registry.example/"));
                assert!(!text.contains("${APPDATA}"));
                assert_eq!(std::fs::read_to_string(&cas_copy).unwrap(), original);
                NodeBackend.ensure_post_install(&ctx, &tv).unwrap();
                assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
            }
            let standalone = ctx.dirs.install_path("npm", "11.0.0");
            std::fs::create_dir_all(&standalone).unwrap();
            crate::store::manifest::Manifest::record_tree(&standalone, "npm", "11.0.0").unwrap();
            crate::backend::npm_cli::NpmBackend
                .ensure_post_install(&ctx, &ToolVersion::new("npm", "11.0.0"))
                .unwrap();
            assert!(std::fs::read_to_string(standalone.join("npmrc"))
                .unwrap()
                .contains(&format!("prefix={expected}")));
            assert!(crate::store::manifest::Manifest::load(&standalone)
                .unwrap()
                .verify(&standalone)
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn npm_defaults_replace_only_a_verified_store_link() {
        use crate::store::{link::LinkMode, manifest::Manifest};
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;

        let temp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(temp.path());
        let root = ctx.dirs.install_path("node", "20.0.0");
        let extracted = temp.path().join("extracted");
        let relative = "lib/node_modules/npm/npmrc";
        let original = "prefix=/example\n";
        let config = root.join(relative);
        std::fs::create_dir_all(extracted.join("lib/node_modules/npm")).unwrap();
        std::fs::write(extracted.join(relative), original).unwrap();
        std::fs::write(extracted.join("shared"), original).unwrap();
        match ctx
            .cas
            .ingest_tree(&extracted, &root, "node", "20.0.0", LinkMode::Symlink)
        {
            Ok(_) => {}
            Err(crate::error::Error::Io { source, .. })
                if cfg!(windows) && source.raw_os_error() == Some(1314) =>
            {
                return
            }
            Err(error) => panic!("{error}"),
        }
        let path = Manifest::manifest_path(&root);
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["artifact_receipt_hash"] = serde_json::json!("unchanged");
        record["extra"] = serde_json::json!([1, 2]);
        let before = serde_json::to_vec(&record).unwrap();
        std::fs::write(&path, &before).unwrap();
        let refresh = || {
            NodeBackend
                .ensure_post_install(&ctx, &ToolVersion::new("node", "20.0.0"))
                .unwrap()
        };
        let object = std::fs::read_link(&config).unwrap();
        let foreign = temp.path().join("foreign");
        std::fs::write(&foreign, original).unwrap();
        std::fs::remove_file(&config).unwrap();
        symlink(&foreign, &config).unwrap();
        refresh();
        assert!(config.is_symlink());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(&config).unwrap();
        symlink(&object, &config).unwrap();
        std::fs::write(&object, "prefix=/changed\n").unwrap();
        refresh();
        assert!(config.is_symlink());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        std::fs::write(&object, original).unwrap();
        refresh();
        assert!(!config.is_symlink());
        assert_eq!(
            std::fs::read_to_string(root.join("shared")).unwrap(),
            original
        );
        let updated: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let hash = crate::store::hash_file(&config).unwrap();
        assert_ne!(hash, blake3::hash(original.as_bytes()).to_hex().to_string());
        record["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["path"] == relative)
            .unwrap()["hash"] = hash.into();
        assert_eq!(updated, record);
    }

    #[test]
    fn native_npm_defaults_preserve_integrity_without_hiding_existing_drift() {
        use crate::store::manifest::Manifest;
        let temp = tempfile::tempdir().unwrap();
        for os in [Os::Linux, Os::Windows] {
            let mut ctx = test_ctx(&temp.path().join(os.node_token()));
            ctx.platform.os = os;
            for (version, original) in [
                (
                    "20.0.0",
                    Some("prefix=${APPDATA}/npm\nregistry=https://registry.example/\n"),
                ),
                ("22.0.0", None),
            ] {
                let root = ctx.dirs.install_path("node", version);
                let npm = root.join(if os == Os::Windows {
                    "node_modules/npm"
                } else {
                    "lib/node_modules/npm"
                });
                std::fs::create_dir_all(&npm).unwrap();
                let config = npm.join("npmrc");
                if let Some(original) = original {
                    std::fs::write(&config, original).unwrap();
                }
                let binary = root.join("runtime-fixture");
                std::fs::write(&binary, "original binary").unwrap();
                Manifest::record_tree(&root, "node", version).unwrap();
                let tv = ToolVersion::new("node", version);
                NodeBackend.ensure_post_install(&ctx, &tv).unwrap();
                assert!(Manifest::load(&root)
                    .unwrap()
                    .verify(&root)
                    .unwrap()
                    .is_empty());
                ctx.dirs.data = ctx.dirs.data.join("relocated");
                NodeBackend.ensure_post_install(&ctx, &tv).unwrap();
                assert!(Manifest::load(&root)
                    .unwrap()
                    .verify(&root)
                    .unwrap()
                    .is_empty());
                let clean = std::fs::read_to_string(&config).unwrap();
                std::fs::write(
                    &config,
                    format!("{clean}registry=https://modified.example/\n"),
                )
                .unwrap();
                std::fs::write(&binary, "modified binary").unwrap();
                NodeBackend.ensure_post_install(&ctx, &tv).unwrap();
                let manifest = Manifest::load(&root).unwrap();
                let drift = manifest.verify(&root).unwrap();
                assert!(
                    drift.iter().any(|item| item.path.ends_with("npm/npmrc")),
                    "{drift:?}"
                );
                assert!(drift.iter().any(|item| item.path == "runtime-fixture"));
                // Repairing defaults must not create a baseline for an old
                // install whose integrity was never recorded.
                std::fs::remove_file(Manifest::manifest_path(&root)).unwrap();
                NodeBackend.ensure_post_install(&ctx, &tv).unwrap();
                assert!(!Manifest::manifest_path(&root).exists());
            }
        }
    }

    #[test]
    fn bundled_npm_uses_the_shared_npm_cache() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(temp.path());
        // Resolve against an empty environment: `exec_env` intentionally keeps a
        // user-provided npm_config_cache, and Windows environment names are
        // case-insensitive, so an ambient NPM_CONFIG_CACHE would otherwise make
        // this assertion depend on the developer's shell.
        let env = crate::cache::manager_env(
            &ctx.dirs.cache,
            &[("npm_config_cache", "npm")],
            false,
            |_| None,
        );
        assert_eq!(
            PathBuf::from(env.get("npm_config_cache").unwrap()),
            ctx.dirs.cache.join("pkg/npm")
        );

        // An npm_config_cache that osdk does not own stays untouched.
        let preserved = crate::cache::manager_env(
            &ctx.dirs.cache,
            &[("npm_config_cache", "npm")],
            false,
            |key| (key == "npm_config_cache").then(|| "/user/cache".to_string()),
        );
        assert!(!preserved.contains_key("npm_config_cache"));
    }

    #[cfg(unix)]
    #[test]
    fn corepack_uses_managed_binary_and_failure_removes_install() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(temp.path());
        let mut version = ToolVersion::new("node", "20.11.1");
        version.options.insert("corepack".into(), "true".into());
        let install = ctx.dirs.install_path("node", &version.version);
        let bin = install.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("corepack");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s|%s\\n' \"$PATH\" \"$*\" > '{}'\n",
                temp.path().join("corepack.log").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        NodeBackend::complete_install(&ctx, &version).unwrap();
        let log = std::fs::read_to_string(temp.path().join("corepack.log")).unwrap();
        assert!(log.starts_with(&bin.display().to_string()));
        assert!(log.contains("enable --install-directory"));

        std::fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
        let error = NodeBackend::complete_install(&ctx, &version).unwrap_err();
        assert!(error.to_string().contains("failed"));
        assert!(!install.exists());
    }
}
