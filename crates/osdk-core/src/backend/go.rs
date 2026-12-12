//! Go backend: downloads official archives from go.dev/dl (or a mirror),
//! verified against the per-file sha256 in the JSON index.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use serde::Deserialize;

use crate::backend::{Backend, Ctx, InstallCtx};
use crate::error::{Error, Result};
use crate::http;
use crate::pipeline::{self, ArchiveKind, Checksum, HashAlgo, InstallPlan, PipelineCtx};
use crate::platform::Os;
use crate::source::Source;
use crate::version::{ToolVersion, VersionInfo};

pub struct GoBackend;

#[derive(Debug, Deserialize)]
struct GoRelease {
    version: String, // e.g. "go1.22.5"
    #[serde(default)]
    stable: bool,
    #[serde(default)]
    files: Vec<GoFile>,
}

#[derive(Debug, Deserialize, Clone)]
struct GoFile {
    filename: String,
    os: String,
    arch: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    kind: String, // "archive" | "installer" | "source"
}

impl GoBackend {
    fn matches_platform(f: &GoFile, ctx: &Ctx) -> bool {
        f.kind == "archive"
            && f.os == ctx.platform.os.go_token()
            && f.arch == ctx.platform.arch.go_token()
    }
}

#[async_trait]
impl Backend for GoBackend {
    fn id(&self) -> &str {
        "go"
    }

    fn aliases(&self) -> &[&str] {
        &["golang"]
    }

    fn default_sources(&self) -> Vec<Source> {
        vec![
            Source::official("official", "https://go.dev/dl/")
                .with_index("https://go.dev/dl/?mode=json&include=all"),
            // Aliyun mirrors the archives; it has no ?mode=json index, so we
            // reuse the official index for discovery and only swap the download
            // host. (index_url points at official.)
            Source::mirror("aliyun", "https://mirrors.aliyun.com/golang/", 10)
                .with_index("https://go.dev/dl/?mode=json&include=all"),
            Source::mirror("google-cn", "https://golang.google.cn/dl/", 20)
                .with_index("https://golang.google.cn/dl/?mode=json&include=all"),
        ]
    }

    fn probe_url(&self, _ctx: &Ctx, source: &Source) -> Option<String> {
        source.index_url.clone()
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let mut last_err: Option<Error> = None;
        for source in &sources {
            let index_url = match &source.index_url {
                Some(u) => u.clone(),
                None => continue,
            };
            let releases: Vec<GoRelease> = match http::get_cached_json(ctx, &index_url).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(source = %source.id, "{}", crate::i18n::trf("log.go_index_fetch_failed", &[("err", &e.to_string())]));
                    last_err = Some(e);
                    continue;
                }
            };
            // go.dev lists newest-first; produce oldest-first.
            let mut out: Vec<VersionInfo> = releases
                .into_iter()
                .rev()
                .filter(|r| r.files.iter().any(|f| Self::matches_platform(f, ctx)))
                .map(|r| VersionInfo {
                    version: normalize_go_version(&r.version),
                    stable: r.stable,
                    lts: None,
                })
                .collect();
            out.retain(|v| !v.version.is_empty());
            return Ok(out);
        }
        Err(last_err.unwrap_or_else(|| Error::NoUsableSource {
            tool: self.id().to_string(),
            tried: sources.len(),
        }))
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ictx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let ctx = ictx.ctx;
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
            pipeline::run(&plan, &pctx).await?;
            return Ok(());
        }
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let version = &tv.version;
        let go_ver = format!("go{version}");

        // Discover the exact archive filename + sha256 from an index.
        let (file, _idx_source) = self.find_file(ctx, &sources, &go_ver).await?;

        let urls: Vec<String> = sources
            .iter()
            .map(|s| http::join_url(&s.download_url, &file.filename))
            .collect();

        let kind = ArchiveKind::from_name(&file.filename)?;
        let checksum = if file.sha256.is_empty() {
            None
        } else {
            Some(Checksum {
                algo: HashAlgo::Sha256,
                hex: file.sha256.clone(),
            })
        };

        let plan = InstallPlan {
            tool: self.id().to_string(),
            version: version.clone(),
            urls,
            file_name: file.filename.clone(),
            kind,
            checksum,
            strip_root: true, // archives wrap everything in a `go/` dir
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
        pipeline::run(&plan, &pctx).await?;
        Ok(())
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        // Archive contains `go/bin`, and we strip the `go/` root, so bin is at
        // <install>/bin. The redirected GOBIN (see exec_env) is added too so the
        // native binaries from `go install x@v` land on PATH like cargo's.
        Ok(vec![
            ctx.dirs.install_path(self.id(), &tv.version).join("bin"),
            ctx.dirs.go_global_bin(),
        ])
    }

    fn exec_env(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<BTreeMap<String, String>> {
        let mut env = BTreeMap::new();
        let root = ctx.dirs.install_path(self.id(), &tv.version);
        env.insert("GOROOT".to_string(), root.display().to_string());
        // Redirect GOBIN so `go install` writes native binaries into osdk
        // space; bin_paths puts this dir on PATH so they work without a reshim.
        env.insert(
            "GOBIN".to_string(),
            ctx.dirs.go_global_bin().display().to_string(),
        );
        // `default_sources` above only governs where the Go *toolchain archive*
        // comes from. Module downloads are a separate channel the go command
        // drives itself through GOPROXY, so mirroring the archive did nothing
        // for `go build` / `go test`: those still went to proxy.golang.org and
        // failed wherever it is unreachable, which reads as osdk's mirror
        // selection "not working" even though it was never in that path.
        //
        // Publish the module proxy as its own ranked source set and hand the
        // best candidate to the go command. `module_proxy_sources` is the
        // configuration-level view (defaults minus disabled, plus custom, sorted
        // by priority) and involves no network: this runs in the shim on every
        // command invocation, where a probe round-trip would be charged to
        // interactive latency. Live probing stays in the install path.
        let original_proxy = super::go_env::process_value("GOPROXY");
        if let Some(proxy) = self.preferred_module_proxy(ctx, &super::go_env::process_value)? {
            env.insert(crate::execution::APPLIED_GOPROXY.to_string(), proxy.clone());
            env.insert("GOPROXY".to_string(), proxy);
        } else if original_proxy != std::env::var("GOPROXY").ok() {
            // Go interprets the empty value as unset and consults its env file.
            env.insert("GOPROXY".to_string(), original_proxy.unwrap_or_default());
        }
        Ok(env)
    }
    fn declared_bin_names(&self) -> Vec<String> {
        vec!["go".into(), "gofmt".into()]
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        // GOBIN applications are standalone global commands, not Go tools.
        let paths = [ctx.dirs.install_path(self.id(), &tv.version).join("bin")];
        let discovered = crate::backend::bin_names_in_dirs(&paths);
        if discovered.is_empty() {
            Ok(self.declared_bin_names())
        } else {
            Ok(discovered)
        }
    }

    fn idiomatic_files(&self) -> &[&str] {
        &["go.mod", ".go-version"]
    }
}

/// The tool id under which the Go *module proxy* sources are configured.
///
/// Deliberately distinct from the `go` backend id: `[sources.go]` selects where
/// the toolchain archive is downloaded from, while this one selects the GOPROXY
/// the go command uses for modules. They are different services with different
/// hosts, and a user disabling a mirror for one must not silently repoint the
/// other. `osdk config` / `[sources."go-modules"]` addresses this set.
pub const GO_MODULE_PROXY_TOOL: &str = "go-modules";

/// The built-in module-proxy candidates, before per-tool configuration.
fn default_module_proxy_sources() -> Vec<Source> {
    vec![
        Source::official("proxy.golang.org", "https://proxy.golang.org"),
        // Same mirror set the `go:` package backend already ships, kept in sync
        // with it so a module resolves identically whether it is fetched by
        // `osdk use go:<tool>` or by a plain `go build`.
        Source::mirror("goproxy.cn", "https://goproxy.cn", 10),
        Source::mirror("aliyun", "https://mirrors.aliyun.com/goproxy", 20),
    ]
}

/// Module-proxy candidates, best-first, without touching the network.
///
/// The upstream default comes first so nothing changes for users who can reach
/// it; mirrors follow by priority and are what make `go build` work on a network
/// where proxy.golang.org is blocked. A configured pin overrides that order.
///
/// Public because `go-modules` is not a backend and so cannot be reached through
/// the registry, yet it carries per-tool source configuration that
/// `osdk source list/add/remove/pin` has to be able to read -- the same shape
/// `self_update` uses for osdk's own release download.
pub fn module_proxy_sources(ctx: &Ctx) -> Vec<Source> {
    let mut sources = crate::source::select::effective_sources_for(
        ctx,
        GO_MODULE_PROXY_TOOL,
        default_module_proxy_sources(),
    );
    // Honour a pin by moving that source to the front rather than dropping the
    // rest. `effective_sources_for` deliberately knows nothing about pins --
    // the ranking path applies them later, after probing -- but this list is
    // consumed directly (no probe runs in the shim), so without this the pin
    // would be written, reported as set, and then silently ignored.
    //
    // The others stay on as fallbacks because GOPROXY is a fallback list, not a
    // single choice: a pin expresses "try this first", and dropping the rest
    // would turn one unreachable host into a hard build failure. A user who
    // wants exactly one endpoint disables the others, which this respects.
    if let Some(pin) = ctx
        .config
        .tool_sources(GO_MODULE_PROXY_TOOL)
        .and_then(|configured| configured.pin.as_deref())
    {
        if let Some(position) = sources.iter().position(|source| source.id == pin) {
            let pinned = sources.remove(position);
            sources.insert(0, pinned);
        }
    }
    sources
}

/// The URL whose download speed stands in for a module-proxy source.
///
/// Probes the `@v/list` endpoint of a small, long-lived, universally mirrored
/// module. A proxy that cannot serve this cannot serve modules at all, so a
/// failure here is a true negative rather than an artefact of the probe. Keep it
/// to a well-known public path: probing an arbitrary module would leak whatever
/// the user happens to depend on to every candidate.
///
/// `direct` is not a mirror and has no endpoint to measure, so it is left
/// unranked; it only ever appears as the final fallback in the emitted GOPROXY.
pub fn module_proxy_probe_url(source: &Source) -> Option<String> {
    let base = source.download_url.trim_end_matches('/');
    crate::backend::go_package::validate_go_proxy(base)
        .ok()
        .map(|()| format!("{base}/golang.org/x/text/@v/list"))
}

/// Probe every module-proxy candidate now and cache the ranking.
pub async fn refresh_module_proxy_sources(ctx: &Ctx) -> Result<Vec<crate::source::ProbeResult>> {
    crate::source::select::refresh_for(
        ctx,
        GO_MODULE_PROXY_TOOL,
        module_proxy_sources(ctx),
        |_ctx, source| module_proxy_probe_url(source),
    )
    .await
}

impl GoBackend {
    /// The GOPROXY value to hand the go command, or `None` to leave it alone.
    ///
    /// Defer to native proxy or privacy settings from the process or Go's
    /// configured environment file. Also return no value when configuration
    /// disables every osdk candidate.
    pub(super) fn preferred_module_proxy(
        &self,
        ctx: &Ctx,
        getenv: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<String>> {
        let native = super::go_env::source_settings(getenv)?;
        if ctx.config.settings.precedence.package_policy("go")
            == crate::config::SourcePrecedence::Native
            && native.contains_key("GOPROXY")
        {
            return Ok(None);
        }
        let mut endpoints = module_proxy_sources(ctx)
            .into_iter()
            .map(|source| source.download_url.trim_end_matches('/').to_string())
            .filter(|url| crate::backend::go_package::validate_go_proxy(url).is_ok())
            .collect::<Vec<_>>();
        if endpoints.is_empty() {
            return Ok(None);
        }
        endpoints.push("direct".to_string());
        // Join with `|`, not `,`. The separator *is* the fallback policy: after a
        // comma the go command only moves on for 404/410 and treats every other
        // error -- crucially a connection timeout -- as terminal, so a
        // comma-joined list still dies on the first unreachable proxy and the
        // mirrors behind it are never tried. That is exactly the case mirrors
        // exist for. A pipe falls back after any error, including non-HTTP ones.
        //
        // The gatekeeper semantics a comma buys (a private proxy answering 403
        // stops the lookup instead of leaking the module path onward) do not
        // apply here: every entry in this list is a public mirror of the same
        // public module set, so there is no private path to leak. A user who
        // needs the gatekeeper behaviour sets GOPROXY themselves, which the
        // check above leaves untouched.
        Ok(Some(endpoints.join("|")))
    }

    /// Find the platform archive file for `go_ver` (e.g. "go1.22.5") by trying
    /// each source's index in order.
    async fn find_file(
        &self,
        ctx: &Ctx,
        sources: &[Source],
        go_ver: &str,
    ) -> Result<(GoFile, String)> {
        let mut last_err: Option<Error> = None;
        for source in sources {
            let index_url = match &source.index_url {
                Some(u) => u.clone(),
                None => continue,
            };
            let releases: Vec<GoRelease> = match http::get_cached_json(ctx, &index_url).await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            if let Some(rel) = releases.iter().find(|r| r.version == go_ver) {
                if let Some(f) = rel.files.iter().find(|f| Self::matches_platform(f, ctx)) {
                    return Ok((f.clone(), source.id.clone()));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::VersionResolve {
            tool: self.id().to_string(),
            spec: go_ver.to_string(),
            hint: Some("no archive for this platform in any source index".into()),
        }))
    }
}

/// Strip the leading `go` from a go.dev version string: "go1.22.5" -> "1.22.5".
fn normalize_go_version(v: &str) -> String {
    v.strip_prefix("go").unwrap_or(v).to_string()
}

/// Go binaries live at archive root on Windows too (go/bin), so no special case
/// beyond the shared `bin` join is needed.
#[allow(dead_code)]
fn _windows_note(_os: Os) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_sources_exclude_unavailable_ustc_mirror() {
        let sources = GoBackend.default_sources();
        assert_eq!(
            sources
                .iter()
                .map(|source| source.id.as_str())
                .collect::<Vec<_>>(),
            ["official", "aliyun", "google-cn"]
        );
    }

    #[test]
    fn redirects_gobin_and_exposes_it_on_bin_paths() {
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some("/tmp/osdk-go-test/data".into()),
            "OSDK_CACHE_DIR" => Some("/tmp/osdk-go-test/cache".into()),
            "OSDK_CONFIG_DIR" => Some("/tmp/osdk-go-test/config".into()),
            _ => None,
        })
        .unwrap();
        let ctx = Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform {
                os: crate::platform::Os::Linux,
                arch: crate::platform::Arch::X64,
                libc: crate::platform::Libc::Glibc,
            },
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store)),
            show_progress: false,
        };
        let tv = ToolVersion::new(GoBackend.id(), "1.26.5");
        let env = GoBackend.exec_env(&ctx, &tv).unwrap();
        assert_eq!(
            PathBuf::from(env.get("GOBIN").unwrap().clone()),
            ctx.dirs.go_global_bin()
        );
        let paths = GoBackend.bin_paths(&ctx, &tv).unwrap();
        assert!(paths.contains(&ctx.dirs.go_global_bin()));
    }
}
