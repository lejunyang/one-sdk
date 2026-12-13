//! Cargo package tools installed with an exact osdk-managed Rust toolchain.
//!
//! Registry packages and HTTPS Git repositories are addressed by the dynamic
//! `cargo:` namespace. Provider commands receive absolute managed tool paths
//! and a private environment, write to owned staging/build scratch, and are
//! published through [`NativeToolLifecycle`].

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::backend::native_tool::{
    self, NativeToolFamily, NativeToolLifecycle, NativeToolPreparation, NativeToolProvider,
    LOCKED_NATIVE_REPLAY_OPTION, LOCKED_NATIVE_RUNTIME_OPTION,
    LOCKED_NATIVE_RUNTIME_VERSION_OPTION,
};
use crate::backend::{Backend, Ctx, InstallCtx};
use crate::error::{Error, Result};
use crate::process::{
    CaptureLimits, CommandOutcome, CommandRunner, CommandSpec, SystemCommandRunner,
};
use crate::source::Source;
use crate::tool::{InstallDependency, InstallDependencyKind, InstallIdentity, ToolId};
use crate::version::{ToolRequest, ToolVersion, VersionInfo, VersionSpec};

const CRATES_IO_SPARSE_INDEX: &str = "sparse+https://index.crates.io/";
const RSPROXY_SPARSE_INDEX: &str = "sparse+https://rsproxy.cn/index/";
const NATIVE_CARGO_SOURCE: &str = "cargo-config";
const CARGO_METADATA_LIMIT: usize = 8 * 1024 * 1024;
const CARGO_METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const CARGO_RESOLUTION_FILE: &str = "cargo-resolution.json";
const CARGO_RESOLUTION_SCHEMA: u32 = 1;
const PROVIDER_OUTPUT_LIMIT: usize = 1024 * 1024;
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(60 * 60);
pub const LOCKED_CARGO_INDEX_OPTION: &str = "__osdk_cargo_index";
static NEXT_METADATA_TEMPORARY: AtomicU64 = AtomicU64::new(0);

pub fn validate_registry_index(value: &str) -> Result<()> {
    let parsed = value
        .strip_prefix("sparse+")
        .ok_or_else(|| Error::config("Cargo registry source must use sparse HTTPS"))?;
    let url = reqwest::Url::parse(parsed)
        .map_err(|_| Error::config("Cargo registry source is invalid"))?;
    let loopback_http = cfg!(test)
        && url.scheme() == "http"
        && url
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|address| address.is_loopback());
    if (url.scheme() != "https" && !loopback_http)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !value.ends_with('/')
        || format!("sparse+{}", url.as_str()) != value
    {
        return Err(Error::config(
            "Cargo registry source must be canonical sparse HTTPS",
        ));
    }
    Ok(())
}

fn native_registry_error(tool: &str, reason: &str) -> Error {
    Error::config(format!(
        "{tool}: {reason}. Configure an anonymous sparse HTTPS registry in `[sources]` \
         with `osdk source add {tool} --id corp --download-url <https-base> \
         --index-url <sparse+https-index>` and select it with `osdk --source corp`"
    ))
}

fn native_registry_index(cargo_home: &Path, tool: &str) -> Result<Option<String>> {
    // Cargo gives the legacy name precedence when both files exist.
    for name in ["config", "config.toml"] {
        let path = cargo_home.join(name);
        let body = match std::fs::read_to_string(&path) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(native_registry_error(
                    tool,
                    "could not read Cargo configuration",
                ))
            }
        };
        let config = toml::from_str::<toml::Table>(&body)
            .map_err(|_| native_registry_error(tool, "could not parse Cargo configuration"))?;
        let Some(sources) = config.get("source") else {
            return Ok(None);
        };
        let sources = sources
            .as_table()
            .ok_or_else(|| native_registry_error(tool, "Cargo [source] must be a table"))?;
        let Some(replacement) = sources
            .get("crates-io")
            .and_then(|source| source.get("replace-with"))
        else {
            return Ok(None);
        };
        let name = replacement
            .as_str()
            .ok_or_else(|| native_registry_error(tool, "replace-with must name a registry"))?;
        let index = if let Some(source) = sources.get(name) {
            if ["replace-with", "git", "directory", "local-registry"]
                .iter()
                .any(|key| source.get(key).is_some())
            {
                return Err(native_registry_error(
                    tool,
                    "Cargo replacement requires a direct registry",
                ));
            }
            source.get("registry")
        } else {
            config
                .get("registries")
                .and_then(|registries| registries.get(name))
                .and_then(|registry| registry.get("index"))
        }
        .and_then(toml::Value::as_str)
        .ok_or_else(|| native_registry_error(tool, "Cargo replacement registry has no index"))?;
        if is_public_git_registry(index) {
            tracing::warn!(
                "public Cargo git-index mirror is unsupported; using the default osdk sources"
            );
            return Ok(None);
        }
        validate_registry_index(index).map_err(|_| native_registry_error(tool, "Cargo replace-with requires a direct sparse HTTPS registry without URL credentials"))?;
        return Ok(Some(index.to_string()));
    }
    Ok(None)
}

fn is_public_sparse_registry(index: &str) -> bool {
    matches!(index, CRATES_IO_SPARSE_INDEX | RSPROXY_SPARSE_INDEX)
}

fn is_public_git_registry(index: &str) -> bool {
    matches!(
        index.trim_end_matches('/'),
        "https://mirrors.ustc.edu.cn/crates.io-index"
            | "https://mirrors.tuna.tsinghua.edu.cn/git/crates.io-index.git"
            | "https://github.com/rust-lang/crates.io-index"
            | "https://rsproxy.cn/crates.io-index"
    )
}

#[cfg(test)]
thread_local! {
    static TEST_CARGO_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The caller's explicit Cargo home, including one replaced by osdk.
pub fn user_cargo_home_override(
    ctx: &Ctx,
    getenv: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let current = getenv("CARGO_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)?;
    if current == ctx.dirs.cargo_home()
        || current == crate::cache::downstream_root(&ctx.dirs.cache).join("cargo")
    {
        getenv("OSDK_ORIG_CARGO_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    } else {
        Some(current)
    }
}

fn user_cargo_home(ctx: &Ctx, getenv: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = TEST_CARGO_HOME.with(|value| value.borrow().clone()) {
        return Some(home);
    }
    user_cargo_home_override(ctx, getenv)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CargoSource {
    Registry { package: String },
    Git { url: String },
}

#[derive(Debug, Deserialize)]
struct CratesResponse {
    versions: Vec<CratesVersion>,
}

fn version_infos(metadata: &CratesResponse) -> Vec<VersionInfo> {
    let mut versions = metadata
        .versions
        .iter()
        .filter(|version| !version.yanked)
        .map(|version| VersionInfo {
            stable: semver::Version::parse(&version.vers)
                .is_ok_and(|version| version.pre.is_empty()),
            version: version.vers.clone(),
            lts: None,
        })
        .collect::<Vec<_>>();
    versions
        .sort_by(|left, right| crate::backend::python::cmp_versions(&left.version, &right.version));
    versions.dedup_by(|left, right| left.version == right.version);
    versions
}

/// Point the whole dependency graph at the selected index, not just the crate
/// being installed.
///
/// `cargo install --index` redirects only the top-level crate; every
/// dependency is still fetched from `crates-io`, so a working mirror plus an
/// unreachable default registry fails on the first transitive dependency
/// (`unable to update registry crates-io`). Source replacement is the
/// mechanism that covers the whole graph. This writes into the stage-private
/// `CARGO_HOME` that `command_env` hands cargo, so the real
/// user config is never copied to the provider. When the selection is
/// the official index there is nothing to replace and no file is written.
fn write_registry_replacement(cargo_home: &Path, tv: &ToolVersion) -> Result<()> {
    let Some(index) = tv.options.get(LOCKED_CARGO_INDEX_OPTION) else {
        return Ok(());
    };
    if index == CRATES_IO_SPARSE_INDEX {
        return Ok(());
    }
    validate_registry_index(index)?;
    let config = cargo_home.join("config.toml");
    let body = format!(
        "[source.crates-io]\nreplace-with = \"osdk-mirror\"\n\n[source.osdk-mirror]\nregistry = \"{index}\"\n"
    );
    std::fs::write(&config, body).map_err(|error| Error::io(&config, error))
}

/// Where a crate lives in a sparse index.
///
/// The registry protocol shards by name length: 1 and 2 character names sit
/// under `1/` and `2/`, three character names under `3/<first>/`, and
/// everything else under `<first two>/<next two>/`. Names are lowercased.
fn sparse_index_crate_path(package: &str) -> String {
    let name = package.to_ascii_lowercase();
    match name.len() {
        0 => name,
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[0..1]),
        _ => format!("{}/{}/{name}", &name[0..2], &name[2..4]),
    }
}

/// The metadata URL for a crate in the source's standard sparse index.
///
/// Probing and fetching both go through here so that a source osdk ranked as
/// healthy is a source it can also read versions from -- and, crucially, one
/// `cargo install` can use, since the index is what cargo itself talks to.
fn crate_metadata_url(source: &Source, package: &str) -> Result<String> {
    let index = registry_index(source)?;
    let base = index
        .strip_prefix("sparse+")
        .expect("registry_index validated the sparse prefix");
    Ok(crate::http::join_url(
        base,
        &sparse_index_crate_path(package),
    ))
}

/// Parse the newline-delimited JSON records served by a sparse registry index.
fn parse_crate_metadata(bytes: &[u8]) -> Result<CratesResponse> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::other("Cargo registry metadata is not valid UTF-8"))?;
    let mut versions = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        versions.push(serde_json::from_str::<CratesVersion>(line)?);
    }
    if versions.is_empty() {
        return Err(Error::other(
            "Cargo registry metadata contained no versions",
        ));
    }
    Ok(CratesResponse { versions })
}

fn registry_index(source: &Source) -> Result<String> {
    let index = source.index_url.clone().ok_or_else(|| {
        Error::config(format!(
            "Cargo source `{}` requires a sparse HTTPS index URL",
            source.id
        ))
    })?;
    validate_registry_index(&index)?;
    Ok(index)
}

fn registry_config_url(source: &Source) -> Result<String> {
    let index = registry_index(source)?;
    let base = index
        .strip_prefix("sparse+")
        .expect("registry_index validated the sparse prefix");
    Ok(crate::http::join_url(base, "config.json"))
}

fn crate_download_url(
    config: &RegistryConfig,
    package: &str,
    release: &CratesVersion,
) -> Result<String> {
    let lower = package.to_ascii_lowercase();
    let sparse_path = sparse_index_crate_path(&lower);
    let prefix = sparse_path
        .rsplit_once('/')
        .map(|(prefix, _)| prefix)
        .unwrap_or_default();
    let mut url = config.dl.clone();
    let templated = [
        "{crate}",
        "{version}",
        "{prefix}",
        "{lowerprefix}",
        "{sha256-checksum}",
    ]
    .iter()
    .any(|marker| url.contains(marker));
    if templated {
        url = url
            .replace("{crate}", package)
            .replace("{version}", &release.vers)
            .replace("{prefix}", prefix)
            .replace("{lowerprefix}", prefix)
            .replace(
                "{sha256-checksum}",
                release.cksum.as_deref().unwrap_or_default(),
            );
    } else {
        url = format!(
            "{}/{}/{}/download",
            url.trim_end_matches('/'),
            package,
            release.vers
        );
    }
    let parsed = reqwest::Url::parse(&url)
        .map_err(|error| Error::config(format!("invalid Cargo crate download URL: {error}")))?;
    let loopback_http = cfg!(test)
        && parsed.scheme() == "http"
        && parsed
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|address| address.is_loopback());
    if (parsed.scheme() != "https" && !loopback_http)
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(Error::config(
            "Cargo crate download URL must use HTTPS without credentials",
        ));
    }
    Ok(url)
}

async fn preflight_crate_artifact(
    ctx: &Ctx,
    source: &Source,
    package: &str,
    release: &CratesVersion,
) -> Result<()> {
    // Legacy/private sparse fixtures may omit the checksum field. Cargo itself
    // remains authoritative for those registries; when the standard checksum is
    // present, validate the concrete download route before committing to it.
    if release.cksum.as_deref().is_none_or(str::is_empty) {
        return Ok(());
    }
    let config_url = registry_config_url(source)?;
    let config: RegistryConfig =
        crate::http::get_cached_source_json(ctx, source, &config_url).await?;
    let url = crate_download_url(&config, package, release)?;
    crate::http::probe_source_artifact(&ctx.client, source, &url, CARGO_METADATA_TIMEOUT).await
}

async fn check_native_registry(ctx: &Ctx, tool: &str, source: &Source) -> Result<()> {
    if source.id != NATIVE_CARGO_SOURCE {
        return Ok(());
    }
    let url = registry_config_url(source)?;
    let response = tokio::time::timeout(CARGO_METADATA_TIMEOUT, async {
        crate::http::get_source_response(&ctx.client, source, &url)
            .await?
            .error_for_status()
            .map_err(|error| Error::network(&url, error))?
            .json::<RegistryConfig>()
            .await
            .map_err(Error::from)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| {
        native_registry_error(
            tool,
            "Cargo replacement registry did not return config.json anonymously",
        )
    })?;
    if response.auth_required {
        return Err(native_registry_error(
            tool,
            "Cargo replacement registry requires authentication",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct CratesVersion {
    vers: String,
    #[serde(default)]
    yanked: bool,
    #[serde(default)]
    cksum: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RegistryConfig {
    dl: String,
    #[serde(default, rename = "auth-required")]
    auth_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CargoResolution {
    schema: u32,
    backend: String,
    version: String,
    source_kind: String,
    source: String,
    replay: String,
}

/// Backend bound to one registry crate or canonical HTTPS Git repository.
pub struct CargoPackageBackend {
    id: String,
    source: CargoSource,
}

impl CargoPackageBackend {
    fn sources_from_cargo_home(
        &self,
        ctx: &Ctx,
        sources: Vec<Source>,
        cargo_home: Option<&Path>,
    ) -> Result<Vec<Source>> {
        if !matches!(self.source, CargoSource::Registry { .. }) {
            return Ok(sources);
        }
        let Some(cargo_home) = cargo_home else {
            return Ok(sources);
        };
        let index = native_registry_index(cargo_home, self.id());
        if matches!(&index, Ok(None)) {
            return Ok(sources);
        }
        if let Some(pin) = ctx
            .config
            .tool_sources(self.id())
            .and_then(|cfg| cfg.pin.as_deref())
        {
            if let Some(source) = sources.iter().find(|source| source.id == pin) {
                return Ok(vec![source.clone()]);
            }
        }
        let Some(index) = index? else {
            unreachable!("no replacement was handled above");
        };
        let base = index
            .strip_prefix("sparse+")
            .expect("validated sparse registry");
        Ok(vec![
            Source::mirror(NATIVE_CARGO_SOURCE, base, 0).with_index(&index)
        ])
    }

    fn validate_replay_source(&self, ctx: &Ctx, options: &BTreeMap<String, String>) -> Result<()> {
        let Some(index) = options.get(LOCKED_CARGO_INDEX_OPTION) else {
            return Ok(());
        };
        validate_registry_index(index)?;
        if is_public_sparse_registry(index) {
            return Ok(());
        }
        let sources = self.sources_from_cargo_home(
            ctx,
            crate::source::select::effective_sources(ctx, self),
            user_cargo_home(ctx, |name| std::env::var_os(name)).as_deref(),
        )?;
        if !sources
            .iter()
            .any(|source| registry_index(source).is_ok_and(|configured| configured == *index))
        {
            return Err(native_registry_error(self.id(), "locked Cargo registry is not configured on this machine; configure the same registry in Cargo or osdk [sources], or relock"));
        }
        Ok(())
    }

    pub fn from_id(id: &str) -> Option<Self> {
        let id = ToolId::parse(id).ok()?;
        if id.namespace() != Some("cargo") {
            return None;
        }
        let subject = id.subject().to_string();
        let source = if subject.starts_with("https://") {
            CargoSource::Git {
                url: subject.clone(),
            }
        } else {
            CargoSource::Registry {
                package: subject.clone(),
            }
        };
        Some(Self {
            id: id.to_string(),
            source,
        })
    }

    fn runtime_version<'a>(&self, options: &'a BTreeMap<String, String>) -> Result<&'a str> {
        match (
            options.get(LOCKED_NATIVE_RUNTIME_OPTION),
            options.get(LOCKED_NATIVE_RUNTIME_VERSION_OPTION),
        ) {
            (Some(runtime), Some(version)) if runtime == "rust" && !version.is_empty() => {
                Ok(version)
            }
            (Some(runtime), _) if runtime != "rust" => Err(Error::config(format!(
                "Cargo tool `{}` requires managed runtime `rust`, got `{runtime}`",
                self.id
            ))),
            _ => Err(Error::config(format!(
                "Cargo tool `{}` requires an exact managed Rust selection; add an exact `rust@<version>` request or configuration",
                self.id
            ))),
        }
    }

    fn runtime_dependency(
        &self,
        ctx: &Ctx,
        options: &BTreeMap<String, String>,
    ) -> Result<InstallDependency> {
        let version = self.runtime_version(options)?;
        let marker = ctx.dirs.install_path("rust", version);
        if !marker.join(".osdk-complete").is_file() {
            return Err(Error::NotInstalled {
                tool: "rust".into(),
                version: version.into(),
            });
        }
        if marker.join(".osdk-linked").exists() {
            return Err(Error::config(
                "Cargo tools require an osdk-managed Rust toolchain; linked Rust toolchains are not reproducible",
            ));
        }
        Ok(InstallDependency {
            kind: InstallDependencyKind::Runtime,
            id: "rust".into(),
            version: version.into(),
            identity: Some(native_tool::rust_runtime_identity(
                &ctx.dirs,
                ctx.platform,
                version,
            )?),
        })
    }

    fn materials(&self, _ctx: &Ctx, tv: &ToolVersion) -> BTreeMap<String, String> {
        match &self.source {
            CargoSource::Registry { package } => BTreeMap::from([
                ("source-kind".into(), "registry".into()),
                ("package".into(), package.clone()),
                (
                    "registry-index".into(),
                    tv.options
                        .get(LOCKED_CARGO_INDEX_OPTION)
                        .cloned()
                        .unwrap_or_else(|| "sparse+https://index.crates.io/".into()),
                ),
            ]),
            CargoSource::Git { url } => BTreeMap::from([
                ("source-kind".into(), "git".into()),
                ("git-url".into(), url.clone()),
                ("git-selector".into(), tv.version.clone()),
            ]),
        }
    }

    fn materials_match(&self, tv: &ToolVersion, actual: &BTreeMap<String, String>) -> bool {
        match &self.source {
            CargoSource::Git { url } => {
                actual
                    == &BTreeMap::from([
                        ("source-kind".into(), "git".into()),
                        ("git-url".into(), url.clone()),
                        ("git-selector".into(), tv.version.clone()),
                    ])
            }
            CargoSource::Registry { package } => {
                if actual.get("source-kind").map(String::as_str) != Some("registry")
                    || actual.get("package").map(String::as_str) != Some(package.as_str())
                    || actual.len() != 3
                {
                    return false;
                }
                let Some(index) = actual.get("registry-index") else {
                    return false;
                };
                if validate_registry_index(index).is_err() {
                    return false;
                }
                tv.options
                    .get(LOCKED_CARGO_INDEX_OPTION)
                    .is_none_or(|expected| expected == index)
            }
        }
    }

    fn lifecycle(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<NativeToolLifecycle> {
        let runtime = self.runtime_dependency(ctx, &tv.options)?;
        let materials = self.materials(ctx, tv);
        NativeToolLifecycle::new(
            &ctx.dirs,
            ctx.platform,
            &self.id,
            &tv.version,
            &tv.options,
            NativeToolFamily::Cargo,
            runtime,
            materials,
        )
    }

    fn selected_lifecycle(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
    ) -> Result<Option<NativeToolLifecycle>> {
        if tv
            .options
            .contains_key(LOCKED_NATIVE_RUNTIME_VERSION_OPTION)
            && tv.options.contains_key(LOCKED_CARGO_INDEX_OPTION)
        {
            return self.lifecycle(ctx, tv).map(Some);
        }
        let expected_options = crate::backend::dynamic::identity_options(&self.id, &tv.options)?;
        let expected_materials = self.materials(ctx, tv);
        let report = crate::inventory::scan_installs(
            &ctx.dirs.installs,
            &crate::inventory::ScanOptions::default(),
        )?;
        let pin_index = if matches!(self.source, CargoSource::Registry { .. }) {
            ctx.config
                .tool_sources(self.id())
                .and_then(|cfg| cfg.pin.as_deref())
                .and_then(|pin| {
                    crate::source::select::effective_sources(ctx, self)
                        .into_iter()
                        .find(|source| source.id == pin)
                })
                .map(|source| registry_index(&source))
                .transpose()?
        } else {
            None
        };
        let mut matching = report.installs.into_iter().filter(|install| {
            let identity = &install.manifest.identity;
            identity.tool == self.id
                && identity.version == tv.version
                && identity.platform == ctx.platform.to_string()
                && identity.scope == crate::tool::InstallScope::Isolated
                && identity.material_options == expected_options
                && pin_index
                    .as_ref()
                    .is_none_or(|index| identity.materials.get("registry-index") == Some(index))
                && (tv.options.contains_key(LOCKED_CARGO_INDEX_OPTION)
                    && identity.materials == expected_materials
                    || !tv.options.contains_key(LOCKED_CARGO_INDEX_OPTION)
                        && self.materials_match(tv, &identity.materials))
                && native_tool::validate_install_candidate(
                    &ctx.dirs,
                    NativeToolFamily::Cargo,
                    &install.install_root,
                    identity,
                )
                .unwrap_or(false)
        });
        let first = matching.next();
        if matching.next().is_some() {
            return Err(Error::other(format!(
                "Cargo tool `{}@{}` has multiple matching managed Rust identities; select it through a lockfile",
                self.id, tv.version
            )));
        }
        first
            .map(|install| {
                NativeToolLifecycle::from_identity(
                    &ctx.dirs,
                    NativeToolFamily::Cargo,
                    install.manifest.identity,
                )
            })
            .transpose()
    }

    fn replay(&self, version: &str) -> &'static str {
        match &self.source {
            CargoSource::Registry { .. } => "version-only",
            CargoSource::Git { .. } if full_revision(version).is_some() => "immutable-revision",
            CargoSource::Git { .. } => "floating-ref",
        }
    }

    async fn registry_selection(&self, ctx: &Ctx, package: &str) -> Result<CratesResponse> {
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let tried = sources.len();
        let mut last_error = None;
        if !ctx.config.settings.offline {
            for source in &sources {
                check_native_registry(ctx, self.id(), source).await?;
                if let Err(error) = registry_index(source) {
                    last_error = Some(error);
                    continue;
                }
                let url = crate_metadata_url(source, package)?;
                match fetch_live_crate_metadata(ctx, source, &url).await {
                    Ok(metadata) => return Ok(metadata),
                    Err(error) => last_error = Some(error),
                }
            }
        }

        for source in sources {
            if let Err(error) = registry_index(&source) {
                if ctx.config.settings.offline {
                    last_error = Some(error);
                }
                continue;
            }
            let url = crate_metadata_url(&source, package)?;
            match read_source_cached_crate_metadata(ctx, &source, &url) {
                Ok(metadata) => {
                    tracing::warn!(
                        source = %source.id,
                        url,
                        "using stale cached Cargo registry metadata after all live sources failed"
                    );
                    return Ok(metadata);
                }
                Err(_) if !ctx.config.settings.offline => {}
                Err(_) => {
                    last_error = Some(Error::other(format!(
                        "offline Cargo metadata cache miss for {url}"
                    )));
                }
            }
        }
        Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
            tool: self.id.clone(),
            tried,
        }))
    }

    async fn registry_selection_for_spec(
        &self,
        ctx: &Ctx,
        package: &str,
        spec: &VersionSpec,
    ) -> Result<(String, Source)> {
        let sources = crate::source::select::ranked_source_list(ctx, self).await?;
        let tried = sources.len();
        let mut last_error = None;
        let mut live_sources = std::collections::BTreeSet::new();
        let mut any_live_metadata = false;

        if !ctx.config.settings.offline {
            for source in &sources {
                check_native_registry(ctx, self.id(), source).await?;
                let url = match crate_metadata_url(source, package) {
                    Ok(url) => url,
                    Err(error) => {
                        last_error = Some(error);
                        continue;
                    }
                };
                let metadata = match fetch_live_crate_metadata(ctx, source, &url).await {
                    Ok(metadata) => {
                        live_sources.insert(source.id.clone());
                        any_live_metadata = true;
                        metadata
                    }
                    Err(error) => {
                        last_error = Some(error);
                        continue;
                    }
                };
                let Some(version) = crate::version::select_version(spec, &version_infos(&metadata))
                    .map(|version| version.version.clone())
                else {
                    continue;
                };
                let release = metadata
                    .versions
                    .iter()
                    .find(|release| release.vers == version && !release.yanked)
                    .expect("selected Cargo version came from this metadata");
                match preflight_crate_artifact(ctx, source, package, release).await {
                    Ok(()) => return Ok((version, source.clone())),
                    Err(error) => {
                        tracing::warn!(
                            source = %source.id,
                            version,
                            error = %error,
                            "Cargo source has metadata but cannot serve the selected crate artifact"
                        );
                        last_error = Some(error);
                    }
                }
            }
        }

        // Fresh metadata is authoritative for yanks and removals. Falling back
        // to an older cached copy after any live index answered could resurrect
        // a release that the registry deliberately withdrew.
        if any_live_metadata {
            return Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
                tool: self.id.clone(),
                tried,
            }));
        }

        for source in sources {
            if live_sources.contains(&source.id) {
                continue;
            }
            let url = match crate_metadata_url(&source, package) {
                Ok(url) => url,
                Err(error) => {
                    if ctx.config.settings.offline {
                        last_error = Some(error);
                    }
                    continue;
                }
            };
            let metadata = match read_source_cached_crate_metadata(ctx, &source, &url) {
                Ok(metadata) => metadata,
                Err(_) if !ctx.config.settings.offline => continue,
                Err(_) => {
                    last_error = Some(Error::other(format!(
                        "offline Cargo metadata cache miss for {url}"
                    )));
                    continue;
                }
            };
            let Some(version) = crate::version::select_version(spec, &version_infos(&metadata))
                .map(|version| version.version.clone())
            else {
                continue;
            };
            if !ctx.config.settings.offline {
                let release = metadata
                    .versions
                    .iter()
                    .find(|release| release.vers == version && !release.yanked)
                    .expect("selected Cargo version came from this metadata");
                if let Err(error) = preflight_crate_artifact(ctx, &source, package, release).await {
                    last_error = Some(error);
                    continue;
                }
            }
            tracing::warn!(
                source = %source.id,
                url,
                "using stale cached Cargo registry metadata after live candidates failed"
            );
            return Ok((version, source));
        }

        Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
            tool: self.id.clone(),
            tried,
        }))
    }

    fn resolution(&self, tv: &ToolVersion) -> CargoResolution {
        let (source_kind, source) = match &self.source {
            CargoSource::Registry { package } => (
                "registry",
                tv.options
                    .get(LOCKED_CARGO_INDEX_OPTION)
                    .cloned()
                    .unwrap_or_else(|| format!("crates.io:{package}")),
            ),
            CargoSource::Git { url } => ("git", url.clone()),
        };
        CargoResolution {
            schema: CARGO_RESOLUTION_SCHEMA,
            backend: self.id.clone(),
            version: tv.version.clone(),
            source_kind: source_kind.into(),
            source,
            replay: self.replay(&tv.version).into(),
        }
    }

    fn resolution_matches(&self, tv: &ToolVersion, actual: &CargoResolution) -> bool {
        if actual.schema != CARGO_RESOLUTION_SCHEMA
            || actual.backend != self.id
            || actual.version != tv.version
            || actual.replay != self.replay(&tv.version)
        {
            return false;
        }
        match &self.source {
            CargoSource::Git { url } => actual.source_kind == "git" && actual.source == *url,
            CargoSource::Registry { .. } => {
                actual.source_kind == "registry"
                    && validate_registry_index(&actual.source).is_ok()
                    && tv
                        .options
                        .get(LOCKED_CARGO_INDEX_OPTION)
                        .is_none_or(|expected| expected == &actual.source)
            }
        }
    }

    fn toolchain_bins(
        &self,
        ctx: &Ctx,
        options: &BTreeMap<String, String>,
    ) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let version = self.runtime_version(options)?;
        let root = crate::backend::rust::RustBackend::exact_toolchain_dir_for_dirs(
            &ctx.dirs,
            ctx.platform,
            version,
        )
        .ok_or_else(|| Error::NotInstalled {
            tool: "rust".into(),
            version: version.into(),
        })?;
        let bin = root.join("bin");
        let cargo = bin.join(format!("cargo{}", ctx.platform.os.exe_suffix()));
        let rustc = bin.join(format!("rustc{}", ctx.platform.os.exe_suffix()));
        if !regular_file(&cargo) || !regular_file(&rustc) {
            return Err(Error::other(format!(
                "managed Rust toolchain `{version}` is missing Cargo or rustc"
            )));
        }
        Ok((bin, cargo, rustc))
    }

    fn command_env(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        stage: &Path,
        toolchain_bin: &Path,
        rustc: &Path,
    ) -> Result<BTreeMap<OsString, OsString>> {
        let home = stage.join("home");
        let cargo_home = stage.join("cargo-home");
        let target = stage.join("target");
        let tmp = stage.join("tmp");
        for path in [&home, &cargo_home, &target, &tmp] {
            std::fs::create_dir_all(path).map_err(|error| Error::io(path, error))?;
        }
        write_registry_replacement(&cargo_home, tv)?;
        let path = sanitized_provider_path(ctx, toolchain_bin, std::env::var_os("PATH"))?;
        let mut env = BTreeMap::from([
            (OsString::from("HOME"), home.into_os_string()),
            (
                OsString::from("USERPROFILE"),
                stage.join("home").into_os_string(),
            ),
            (OsString::from("CARGO_HOME"), cargo_home.into_os_string()),
            (OsString::from("CARGO_TARGET_DIR"), target.into_os_string()),
            (
                OsString::from("CARGO_INSTALL_ROOT"),
                stage.as_os_str().to_owned(),
            ),
            (
                OsString::from("RUSTUP_HOME"),
                ctx.dirs.rustup_home().into_os_string(),
            ),
            (OsString::from("RUSTC"), rustc.as_os_str().to_owned()),
            (OsString::from("PATH"), path),
            (OsString::from("TMPDIR"), tmp.into_os_string()),
            (OsString::from("TEMP"), stage.join("tmp").into_os_string()),
            (OsString::from("TMP"), stage.join("tmp").into_os_string()),
            (OsString::from("CARGO_TERM_COLOR"), OsString::from("never")),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
        ]);
        // Cargo downloads through libcurl, and on Windows a child process
        // without these cannot resolve a hostname at all: the index fetch dies
        // with `Could not resolve host: index.crates.io` while the very same
        // URL answers fine from a shell. Measured directly -- dropping only
        // `SystemRoot` turns curl exit 0 into exit 6. `go_package` and
        // `native_npm` already carry these for the same reason; this was the
        // one provider path that did not, so every `cargo:` install failed
        // on Windows right after osdk had proved the registry reachable.
        if ctx.platform.os == crate::platform::Os::Windows {
            // Two separate needs, both measured on a real host:
            //   * libcurl cannot resolve a hostname without `SystemRoot`
            //     (dropping just that one turns curl exit 0 into exit 6);
            //   * rustc finds the MSVC linker through the Visual Studio
            //     instance manifests under `ProgramData`, so without it the
            //     build dies with `linker \`link.exe\` not found` even though
            //     Build Tools are installed. `ProgramFiles`/(x86) are the
            //     roots it walks from there.
            env.extend(crate::process::inherited_env_allowlist(&[
                "SystemRoot",
                "SYSTEMROOT",
                "WINDIR",
                "ComSpec",
                "PATHEXT",
                "ProgramData",
                "ProgramFiles",
                "ProgramFiles(x86)",
            ]));
        }
        // A mirror or corporate egress is usually expressed as a proxy in the
        // environment. osdk's own client reads it, so resolving the version
        // succeeds; without forwarding it the `cargo install` that follows
        // would fail against a network osdk just probed successfully.
        env.extend(crate::process::inherited_env_allowlist(&[
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "no_proxy",
        ]));
        Ok(env)
    }

    fn cargo_install_args(&self, tv: &ToolVersion, stage: &Path) -> Result<Vec<OsString>> {
        let mut args = vec![
            OsString::from("install"),
            OsString::from("--root"),
            stage.as_os_str().to_owned(),
            OsString::from("--no-track"),
        ];
        match &self.source {
            CargoSource::Registry { package } => {
                args.push(OsString::from("--version"));
                args.push(OsString::from(format!("={}", tv.version)));
                args.push(OsString::from(package));
            }
            CargoSource::Git { url } => {
                args.push(OsString::from("--git"));
                args.push(OsString::from(url));
                match git_selector(&tv.version)? {
                    GitSelector::Head => {}
                    GitSelector::Tag(value) => {
                        args.push(OsString::from("--tag"));
                        args.push(OsString::from(value));
                    }
                    GitSelector::Branch(value) => {
                        args.push(OsString::from("--branch"));
                        args.push(OsString::from(value));
                    }
                    GitSelector::Revision(value) => {
                        args.push(OsString::from("--rev"));
                        args.push(OsString::from(value));
                    }
                }
                if let Some(package) = tv.options.get("crate") {
                    args.push(OsString::from(package));
                }
            }
        }
        append_build_options(&mut args, &tv.options);
        if let Some(index) = tv.options.get(LOCKED_CARGO_INDEX_OPTION) {
            args.push(OsString::from("--index"));
            args.push(OsString::from(index));
        }
        Ok(args)
    }

    fn binstall_args(&self, tv: &ToolVersion, stage: &Path) -> Vec<OsString> {
        let CargoSource::Registry { package } = &self.source else {
            unreachable!("Git sources are never binstall eligible");
        };
        let mut args = vec![
            OsString::from("--no-confirm"),
            OsString::from("--disable-telemetry"),
            OsString::from("--no-discover-github-token"),
            OsString::from("--disable-strategies"),
            OsString::from("compile,quick-install"),
            OsString::from("--no-track"),
            OsString::from("--root"),
            stage.as_os_str().to_owned(),
            OsString::from("--version"),
            OsString::from(format!("={}", tv.version)),
        ];
        if let Some(bin) = tv.options.get("bin") {
            args.push(OsString::from("--bin"));
            args.push(OsString::from(bin));
        }
        if option_enabled(&tv.options, "locked") {
            args.push(OsString::from("--locked"));
        }
        if let Some(index) = tv.options.get(LOCKED_CARGO_INDEX_OPTION) {
            args.push(OsString::from("--index"));
            args.push(OsString::from(index));
        }
        args.push(OsString::from(package));
        args
    }

    fn binstall_eligible(&self, ctx: &Ctx, tv: &ToolVersion) -> bool {
        if ctx.config.settings.offline
            || !matches!(self.source, CargoSource::Registry { .. })
            || matches!(&self.source, CargoSource::Registry { package } if package == "cargo-binstall")
            || tv.options.contains_key("features")
            || tv.options.get("default-features").map(String::as_str) == Some("false")
            // An arbitrary index can contain private crates. Binstall may
            // discover assets on external hosts; Cargo uses the selected index.
            || tv.options.get(LOCKED_CARGO_INDEX_OPTION).is_some_and(|index| {
                !is_public_sparse_registry(index)
            })
        {
            return false;
        }
        controlled_binstall(ctx).is_some()
    }

    fn run_provider(
        &self,
        runner: &dyn CommandRunner,
        program: &Path,
        args: Vec<OsString>,
        env: &BTreeMap<OsString, OsString>,
        cwd: &Path,
        provider: &str,
    ) -> ProviderStatus {
        let command = CommandSpec::new(program.as_os_str().to_owned())
            .args(args)
            .envs(env.clone())
            .current_dir(cwd)
            .clear_env();
        match runner.run_captured(
            &command,
            CaptureLimits::new(
                PROVIDER_TIMEOUT,
                PROVIDER_OUTPUT_LIMIT,
                PROVIDER_OUTPUT_LIMIT,
            ),
        ) {
            CommandOutcome::Exited { status, output: _ } if status.success() => {
                ProviderStatus::Success
            }
            CommandOutcome::Exited { status, output } => ProviderStatus::Exit {
                code: status.code(),
                error: provider_error(provider, status.to_string(), &output.stderr),
            },
            outcome => ProviderStatus::Failure(outcome_error(provider, &outcome)),
        }
    }

    async fn install_with_runner(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        runner: &dyn CommandRunner,
    ) -> Result<()> {
        if ctx.config.settings.offline
            && matches!(self.source, CargoSource::Registry { .. })
            && !tv.options.contains_key(LOCKED_CARGO_INDEX_OPTION)
        {
            if self.selected_lifecycle(ctx, tv)?.is_some() {
                return Ok(());
            }
            return Err(Error::other(format!(
                "offline Cargo install requires an already complete matching install for `{}`; Cargo native locks do not contain a complete source graph",
                self.id
            )));
        }
        let lifecycle = self.lifecycle(ctx, tv)?;
        let NativeToolPreparation::Staged(mut stage) = lifecycle.prepare(&ctx.dirs).await? else {
            return Ok(());
        };
        if ctx.config.settings.offline {
            return Err(Error::other(format!(
                "offline Cargo install requires an already complete matching install for `{}`; Cargo native locks do not contain a complete source graph",
                self.id
            )));
        }
        if self.binstall_eligible(ctx, tv) {
            let (toolchain_bin, _cargo, rustc) = self.toolchain_bins(ctx, &tv.options)?;
            let stage_root = stage.path().to_path_buf();
            let env = self.command_env(ctx, tv, &stage_root, &toolchain_bin, &rustc)?;
            let binstall = controlled_binstall(ctx).expect("eligibility checked");
            match self.run_provider(
                runner,
                &binstall,
                self.binstall_args(tv, &stage_root),
                &env,
                &stage_root,
                "cargo-binstall",
            ) {
                ProviderStatus::Success => {
                    reject_provider_resolution(&stage_root)?;
                    stage.retain_bin_only()?;
                    write_resolution(stage.path(), &self.resolution(tv))?;
                    stage.publish(NativeToolProvider::CargoBinstall)?;
                    return Ok(());
                }
                ProviderStatus::Exit { code: Some(94), .. } => stage.reset()?,
                ProviderStatus::Exit { error, .. } | ProviderStatus::Failure(error) => {
                    return Err(error);
                }
            }
        }

        let (toolchain_bin, cargo, rustc) = self.toolchain_bins(ctx, &tv.options)?;
        let mut env = self.command_env(ctx, tv, stage.path(), &toolchain_bin, &rustc)?;
        // LLVM's output-file temporary-name template treats every percent sign
        // in the full output path as a placeholder. Git selector directories
        // contain percent escapes, so compile in private scratch outside that
        // encoded stage while Cargo still installs binaries into the stage.
        // Keep the guard alive through the provider and clean it on both paths.
        let build_scratch = if stage.path().to_string_lossy().contains('%') {
            Some(
                tempfile::Builder::new()
                    .prefix("osdk-cargo-build-")
                    .tempdir_in(&ctx.dirs.cache)
                    .map_err(|error| Error::io(&ctx.dirs.cache, error))?,
            )
        } else {
            None
        };
        if let Some(scratch) = &build_scratch {
            env.insert(
                OsString::from("CARGO_TARGET_DIR"),
                scratch.path().as_os_str().to_owned(),
            );
        }
        match self.run_provider(
            runner,
            &cargo,
            self.cargo_install_args(tv, stage.path())?,
            &env,
            stage.path(),
            "cargo install",
        ) {
            ProviderStatus::Success => {}
            ProviderStatus::Exit { error, .. } | ProviderStatus::Failure(error) => {
                return Err(error)
            }
        }
        reject_provider_resolution(stage.path())?;
        stage.retain_bin_only()?;
        write_resolution(stage.path(), &self.resolution(tv))?;
        stage.publish(NativeToolProvider::CargoInstall)?;
        Ok(())
    }
}

enum ProviderStatus {
    Success,
    Exit { code: Option<i32>, error: Error },
    Failure(Error),
}

enum GitSelector<'a> {
    Head,
    Tag(&'a str),
    Branch(&'a str),
    Revision(&'a str),
}

fn git_selector(version: &str) -> Result<GitSelector<'_>> {
    if version == "latest" {
        Ok(GitSelector::Head)
    } else if let Some(value) = version.strip_prefix("tag:") {
        Ok(GitSelector::Tag(value))
    } else if let Some(value) = version.strip_prefix("branch:") {
        Ok(GitSelector::Branch(value))
    } else if let Some(value) = full_revision(version) {
        Ok(GitSelector::Revision(value))
    } else {
        Err(Error::config(format!(
            "unsupported Cargo Git selector `{version}`"
        )))
    }
}

fn full_revision(version: &str) -> Option<&str> {
    let value = version.strip_prefix("rev:")?;
    (value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')))
    .then_some(value)
}

fn append_build_options(args: &mut Vec<OsString>, options: &BTreeMap<String, String>) {
    if let Some(features) = options.get("features") {
        args.push(OsString::from("--features"));
        args.push(OsString::from(features));
    }
    if options.get("default-features").map(String::as_str) == Some("false") {
        args.push(OsString::from("--no-default-features"));
    }
    if let Some(bin) = options.get("bin") {
        args.push(OsString::from("--bin"));
        args.push(OsString::from(bin));
    }
    if option_enabled(options, "locked") {
        args.push(OsString::from("--locked"));
    }
}

fn option_enabled(options: &BTreeMap<String, String>, name: &str) -> bool {
    options.get(name).map(String::as_str) == Some("true")
}

fn sanitized_provider_path(
    ctx: &Ctx,
    toolchain_bin: &Path,
    inherited: Option<OsString>,
) -> Result<OsString> {
    let cargo_bin = ctx.dirs.cargo_home().join("bin");
    let shims = ctx.dirs.shims();
    let mut paths = vec![toolchain_bin.to_path_buf()];
    if let Some(inherited) = inherited {
        for path in std::env::split_paths(&inherited) {
            if path.as_os_str().is_empty()
                || path == toolchain_bin
                || path == cargo_bin
                || path == shims
                || paths.iter().any(|existing| existing == &path)
            {
                continue;
            }
            paths.push(path);
        }
    }
    std::env::join_paths(paths)
        .map_err(|error| Error::config(format!("invalid sanitized provider PATH: {error}")))
}

fn controlled_binstall(ctx: &Ctx) -> Option<PathBuf> {
    let name = format!("cargo-binstall{}", ctx.platform.os.exe_suffix());
    let path = ctx.dirs.cargo_home().join("bin").join(name);
    regular_file(&path).then_some(path)
}

fn reject_provider_resolution(root: &Path) -> Result<()> {
    let path = root.join(CARGO_RESOLUTION_FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io(&path, error)),
        Ok(_) => Err(Error::other(format!(
            "Cargo provider wrote reserved metadata path {}",
            path.display()
        ))),
    }
}

fn write_resolution(root: &Path, resolution: &CargoResolution) -> Result<()> {
    let path = root.join(CARGO_RESOLUTION_FILE);
    let bytes = serde_json::to_vec_pretty(resolution)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write as _;
    let mut file = options.open(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::other(format!(
                "Cargo provider wrote reserved metadata path {}",
                path.display()
            ))
        } else {
            Error::io(&path, error)
        }
    })?;
    file.write_all(&bytes)
        .map_err(|error| Error::io(&path, error))
}

fn load_resolution(root: &Path) -> Result<CargoResolution> {
    let path = root.join(CARGO_RESOLUTION_FILE);
    let bytes = crate::inventory::read_stable_regular_file(&path, 64 * 1024)
        .map_err(|error| Error::io(&path, error))?;
    let resolution: CargoResolution = serde_json::from_slice(&bytes)?;
    if resolution.schema != CARGO_RESOLUTION_SCHEMA {
        return Err(Error::config("unsupported Cargo resolution schema"));
    }
    Ok(resolution)
}

fn provider_error(provider: &str, status: String, stderr: &[u8]) -> Error {
    let stderr = String::from_utf8_lossy(stderr);
    let stderr = stderr.trim();
    Error::Command {
        cmd: provider.into(),
        status,
        stderr: (!stderr.is_empty()).then(|| stderr.to_string()),
    }
}

fn outcome_error(provider: &str, outcome: &CommandOutcome) -> Error {
    Error::other(format!("{provider} could not run: {outcome:?}"))
}

fn regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

#[async_trait]
impl Backend for CargoPackageBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn default_sources(&self) -> Vec<Source> {
        match self.source {
            CargoSource::Registry { .. } => vec![
                Source::official("crates-io", "https://index.crates.io/")
                    .with_index(CRATES_IO_SPARSE_INDEX),
                Source::mirror("rsproxy", "https://rsproxy.cn/index/", 10)
                    .with_index(RSPROXY_SPARSE_INDEX),
            ],
            CargoSource::Git { .. } => Vec::new(),
        }
    }

    /// Probe the endpoint cargo itself depends on: the sparse index, not the
    /// web API.
    ///
    /// A mirror is free to serve only the index, so probing a vendor-specific
    /// API can reject a registry Cargo itself could use. The crate entry is a
    /// stronger probe than `config.json`: it verifies both index reachability
    /// and availability of the requested package.
    fn probe_url(&self, _ctx: &Ctx, source: &Source) -> Option<String> {
        if source.id == NATIVE_CARGO_SOURCE {
            return registry_config_url(source).ok();
        }
        match &self.source {
            CargoSource::Registry { package } => crate_metadata_url(source, package).ok(),
            CargoSource::Git { .. } => None,
        }
    }

    #[cfg(feature = "install")]
    fn restrict_sources(&self, ctx: &Ctx, sources: Vec<Source>) -> Result<Vec<Source>> {
        let home = user_cargo_home(ctx, |name| std::env::var_os(name));
        self.sources_from_cargo_home(ctx, sources, home.as_deref())
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        let CargoSource::Registry { package } = &self.source else {
            return Ok(Vec::new());
        };
        let metadata = self.registry_selection(ctx, package).await?;
        Ok(version_infos(&metadata))
    }

    #[cfg(feature = "install")]
    async fn resolve_version(&self, ctx: &Ctx, req: &ToolRequest) -> Result<ToolVersion> {
        let id = ToolId::parse(&req.backend)?;
        crate::tool::validate_dynamic_selector(&id, Some(&req.spec.to_string()))?;
        crate::backend::dynamic::validate_options(&self.id, &req.options)?;
        let (version, selected_source) = match &self.source {
            CargoSource::Registry { package } => {
                let (version, source) = match &req.spec {
                    VersionSpec::Exact(version)
                        if req.options.contains_key(LOCKED_CARGO_INDEX_OPTION) =>
                    {
                        self.validate_replay_source(ctx, &req.options)?;
                        (version.clone(), None)
                    }
                    VersionSpec::Exact(version) if ctx.config.settings.offline => (
                        version.clone(),
                        Some(crate::source::select::active_source(ctx, self).await?),
                    ),
                    VersionSpec::Exact(version) => {
                        let (exact, source) = self
                            .registry_selection_for_spec(
                                ctx,
                                package,
                                &VersionSpec::Exact(version.clone()),
                            )
                            .await
                            .map_err(|error| Error::VersionResolve {
                            tool: self.id.clone(),
                            spec: req.spec.to_string(),
                            hint: Some(format!(
                                "exact Cargo registry release is missing or yanked, or its artifact is unavailable: {error}"
                            )),
                        })?;
                        (exact, Some(source))
                    }
                    VersionSpec::Latest | VersionSpec::Prefix(_) => {
                        let (version, source) = self
                            .registry_selection_for_spec(ctx, package, &req.spec)
                            .await
                            .map_err(|error| Error::VersionResolve {
                                tool: self.id.clone(),
                                spec: req.spec.to_string(),
                                hint: Some(format!(
                                    "no matching downloadable non-yanked Cargo registry release found: {error}"
                                )),
                            })?;
                        (version, Some(source))
                    }
                    _ => {
                        return Err(Error::VersionResolve {
                            tool: self.id.clone(),
                            spec: req.spec.to_string(),
                            hint: Some("Cargo registry tools require latest, an exact version, or a numeric prefix".into()),
                        });
                    }
                };
                (version, source)
            }
            CargoSource::Git { .. } => match &req.spec {
                VersionSpec::Latest => ("latest".into(), None),
                VersionSpec::Prefix(selector) => (selector.clone(), None),
                VersionSpec::Exact(selector) => (selector.clone(), None),
                _ => {
                    return Err(Error::VersionResolve {
                        tool: self.id.clone(),
                        spec: req.spec.to_string(),
                        hint: Some(
                            "Cargo Git tools require tag:, branch:, or rev:<40 lowercase hex>"
                                .into(),
                        ),
                    });
                }
            },
        };
        let mut resolved = ToolVersion::new(&self.id, version);
        resolved.options = req.options.clone();
        if let Some(source) = selected_source {
            resolved
                .options
                .insert(LOCKED_CARGO_INDEX_OPTION.into(), registry_index(&source)?);
        }
        resolved.options.insert(
            LOCKED_NATIVE_REPLAY_OPTION.into(),
            self.replay(&resolved.version).into(),
        );
        Ok(resolved)
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ctx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        self.install_with_runner(ctx.ctx, tv, &SystemCommandRunner)
            .await
    }

    #[cfg(feature = "install")]
    async fn uninstall(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        let Some(lifecycle) = self.selected_lifecycle(ctx, tv)? else {
            return Ok(());
        };
        lifecycle.uninstall().await?;
        Ok(())
    }

    #[cfg(feature = "install")]
    fn install_matches_source(
        &self,
        _ctx: &Ctx,
        _tv: &ToolVersion,
        _root: &Path,
        identity: &InstallIdentity,
        source: &Source,
    ) -> Result<bool> {
        if matches!(self.source, CargoSource::Git { .. }) {
            return Ok(true);
        }
        Ok(identity.materials.get("registry-index") == Some(&registry_index(source)?))
    }

    fn ensure_post_install(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        self.validate_replay_source(ctx, &tv.options)
    }

    fn list_installed(&self, ctx: &Ctx) -> Result<Vec<String>> {
        native_tool::list_installed(&ctx.dirs, ctx.platform, NativeToolFamily::Cargo, &self.id)
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        let Some(lifecycle) = self.selected_lifecycle(ctx, tv)? else {
            return Ok(Vec::new());
        };
        Ok(lifecycle
            .validate_complete(&ctx.dirs)?
            .then(|| lifecycle.install_root().join("bin"))
            .into_iter()
            .collect())
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        let Some(lifecycle) = self.selected_lifecycle(ctx, tv)? else {
            return Err(Error::NotInstalled {
                tool: self.id.clone(),
                version: tv.version.clone(),
            });
        };
        if !lifecycle.validate_complete(&ctx.dirs)? {
            return Err(Error::NotInstalled {
                tool: self.id.clone(),
                version: tv.version.clone(),
            });
        }
        let receipt = native_tool::load_receipt(lifecycle.install_root())?;
        Ok(receipt
            .bins
            .into_iter()
            .map(|bin| {
                Path::new(&bin.path)
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect())
    }

    fn dynamic_install_identity(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
    ) -> Result<Option<InstallIdentity>> {
        // A registry install is deterministic only when both halves of its
        // replay identity are present. Runtime-only requests occur after the
        // CLI has bound the managed Rust dependency but before a project lock
        // has supplied the selected registry. Treating those as locked made us
        // compute a synthetic crates.io identity instead of discovering the
        // complete install selected from another registry (for example
        // rsproxy), so `install` printed "already installed" and `exec`
        // immediately reported that no selected install existed.
        let has_runtime = tv
            .options
            .contains_key(LOCKED_NATIVE_RUNTIME_VERSION_OPTION);
        let has_source = match &self.source {
            CargoSource::Registry { .. } => tv.options.contains_key(LOCKED_CARGO_INDEX_OPTION),
            CargoSource::Git { .. } => true,
        };
        if !has_runtime || !has_source {
            return Ok(None);
        }
        self.lifecycle(ctx, tv)
            .map(|lifecycle| Some(lifecycle.identity().clone()))
    }

    fn validate_dynamic_install(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        install_root: &Path,
        identity: &InstallIdentity,
    ) -> Result<bool> {
        if identity.tool != self.id
            || identity.version != tv.version
            || !self.materials_match(tv, &identity.materials)
            || identity.material_options
                != crate::backend::dynamic::identity_options(&self.id, &tv.options)?
        {
            return Ok(false);
        }
        if let Some(pin) = ctx
            .config
            .tool_sources(self.id())
            .and_then(|cfg| cfg.pin.as_deref())
        {
            let sources = crate::source::select::effective_sources(ctx, self);
            if let Some(source) = sources.iter().find(|source| source.id == pin) {
                if matches!(self.source, CargoSource::Registry { .. })
                    && identity.materials.get("registry-index") != Some(&registry_index(source)?)
                {
                    return Ok(false);
                }
            }
        }
        if !self.resolution_matches(tv, &load_resolution(install_root)?) {
            return Ok(false);
        }
        NativeToolLifecycle::from_identity(&ctx.dirs, NativeToolFamily::Cargo, identity.clone())?
            .validate_dynamic_install(&ctx.dirs, install_root, identity)
    }
}

async fn fetch_live_crate_metadata(
    ctx: &Ctx,
    source: &Source,
    url: &str,
) -> Result<CratesResponse> {
    let cache = crate::http::source_metadata_cache_path(ctx, source, url)?;
    let fresh = async {
        let response = crate::http::get_source_response(&ctx.client, source, url)
            .await?
            .error_for_status()
            .map_err(|error| Error::network(url, error))?;
        if response
            .content_length()
            .is_some_and(|size| size > CARGO_METADATA_LIMIT as u64)
        {
            return Err(Error::other(
                "Cargo registry metadata exceeds the 8 MiB limit",
            ));
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| Error::network(url, error))?;
            if bytes.len().saturating_add(chunk.len()) > CARGO_METADATA_LIMIT {
                return Err(Error::other(
                    "Cargo registry metadata exceeds the 8 MiB limit",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok::<_, Error>(bytes)
    };
    let bytes = match tokio::time::timeout(CARGO_METADATA_TIMEOUT, fresh).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Err(Error::other(
                "Cargo registry metadata exceeded the 30 second timeout",
            ))
        }
    };
    let parsed = parse_crate_metadata(&bytes)?;
    if let Some(parent) = cache.parent() {
        std::fs::create_dir_all(parent).map_err(|error| Error::io(parent, error))?;
    }
    let serial = NEXT_METADATA_TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = cache.with_extension(format!("tmp-{}-{serial}", std::process::id()));
    if std::fs::write(&temporary, &bytes).is_ok() {
        let _ = std::fs::rename(&temporary, &cache);
        let _ = std::fs::remove_file(&temporary);
    }
    Ok(parsed)
}

fn read_source_cached_crate_metadata(
    ctx: &Ctx,
    source: &Source,
    url: &str,
) -> Result<CratesResponse> {
    let cache = crate::http::source_metadata_cache_path(ctx, source, url)?;
    read_cached_crate_metadata(&cache)
}

fn read_cached_crate_metadata(path: &Path) -> Result<CratesResponse> {
    let bytes = crate::inventory::read_stable_regular_file(path, CARGO_METADATA_LIMIT as u64)
        .map_err(|error| Error::io(path, error))?;
    parse_crate_metadata(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use crate::config::{Config, Settings};
    use crate::dirs::Dirs;
    use crate::platform::Platform;
    use crate::process::CapturedOutput;
    use crate::store::Cas;

    fn context(root: &Path, offline: bool) -> Ctx {
        TEST_CARGO_HOME.with(|value| {
            *value.borrow_mut() = std::env::var_os("OSDK_NATIVE_CARGO_TEST_CHILD")
                .is_none()
                .then(|| root.join("user-cargo"))
        });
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
            platform: Platform::current(),
            config: Config {
                settings: Settings {
                    offline,
                    ..Default::default()
                },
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

    struct MetadataServer {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        shutdown: Option<mpsc::Sender<()>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MetadataServer {
        fn start(responses: Vec<(&'static str, &'static str, &'static str)>) -> Self {
            Self::start_owned(
                responses
                    .into_iter()
                    .map(|(path, status, body)| (path.into(), status.into(), body.into()))
                    .collect(),
            )
        }

        fn start_owned(responses: Vec<(String, String, String)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let server_requests = Arc::clone(&requests);
            let (shutdown, shutdown_rx) = mpsc::channel();
            let handle = thread::spawn(move || loop {
                if shutdown_rx.try_recv().is_ok() {
                    break;
                }
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Accepted sockets inherit nonblocking mode on Windows.
                        // Restore blocking reads so a partial request cannot be
                        // mistaken for a failed fixture response under Wine/CI.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut request = Vec::new();
                        let mut buffer = [0u8; 1024];
                        while !request.ends_with(b"\r\n\r\n") {
                            let read = stream.read(&mut buffer).unwrap();
                            if read == 0 {
                                break;
                            }
                            request.extend_from_slice(&buffer[..read]);
                        }
                        let request = String::from_utf8(request).unwrap();
                        assert!(!request.to_ascii_lowercase().contains("\r\nauthorization:"));
                        let path = request
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("/")
                            .to_string();
                        server_requests.lock().unwrap().push(path.clone());
                        let (status, body) = responses
                            .iter()
                            .find(|(expected, _, _)| expected == &path)
                            .map(|(_, status, body)| (status.as_str(), body.as_str()))
                            .unwrap_or(("404 Not Found", ""));
                        write!(
                                stream,
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("metadata server failed: {error}"),
                }
            });
            Self {
                base_url,
                requests,
                shutdown: Some(shutdown),
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for MetadataServer {
        fn drop(&mut self) {
            if let Some(shutdown) = self.shutdown.take() {
                let _ = shutdown.send(());
            }
            if let Some(handle) = self.handle.take() {
                handle.join().unwrap();
            }
        }
    }

    fn configure_registry_sources(
        ctx: &mut Ctx,
        backend: &CargoPackageBackend,
        base_url: &str,
    ) -> (Source, Source) {
        let preferred = Source::mirror("preferred", "https://unused.example.test", 0)
            .with_index(&format!("sparse+{base_url}/preferred/"));
        let fallback = Source::mirror("fallback", "https://unused.example.test", 10)
            .with_index(&format!("sparse+{base_url}/fallback/"));
        ctx.config.sources.selection = crate::source::Selection::Ordered;
        ctx.config.sources.per_tool.insert(
            backend.id().into(),
            crate::config::ToolSources {
                disable: vec!["crates-io".into(), "rsproxy".into()],
                custom: vec![preferred.clone(), fallback.clone()],
                ..Default::default()
            },
        );
        (preferred, fallback)
    }

    fn write_crate_metadata_cache(ctx: &Ctx, source: &Source, package: &str, body: &[u8]) {
        let url = crate_metadata_url(source, package).unwrap();
        let cache = crate::http::source_metadata_cache_path(ctx, source, &url).unwrap();
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::write(cache, body).unwrap();
    }

    fn write_executable(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn managed_rust(ctx: &Ctx, version: &str) {
        let root = ctx.dirs.rustup_home().join("toolchains").join(version);
        write_executable(
            &root
                .join("bin")
                .join(format!("cargo{}", ctx.platform.os.exe_suffix())),
            b"cargo",
        );
        write_executable(
            &root
                .join("bin")
                .join(format!("rustc{}", ctx.platform.os.exe_suffix())),
            b"rustc",
        );
        let rustlib = root
            .join("lib/rustlib")
            .join(ctx.platform.llvm_triple())
            .join("lib");
        std::fs::create_dir_all(&rustlib).unwrap();
        std::fs::write(rustlib.join("libstd-fixture.rlib"), b"std").unwrap();
        std::fs::write(root.join("lib/librustc_driver-fixture.so"), b"driver").unwrap();
        std::fs::write(
            root.join("lib/rustlib/manifest-rustc-fixture"),
            format!("file:bin/rustc{}", ctx.platform.os.exe_suffix()),
        )
        .unwrap();
        std::fs::write(
            root.join("lib/rustlib/manifest-rust-std-fixture"),
            b"file:libstd-fixture.rlib",
        )
        .unwrap();
        std::fs::write(
            root.join("lib/rustlib/manifest-cargo-fixture"),
            format!("file:bin/cargo{}", ctx.platform.os.exe_suffix()),
        )
        .unwrap();
        let marker = ctx.dirs.install_path("rust", version);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), b"").unwrap();
    }

    fn version(backend: &CargoPackageBackend, runtime: &str) -> ToolVersion {
        let mut version = ToolVersion::new(backend.id(), "14.1.1");
        version.options.extend(BTreeMap::from([
            (LOCKED_NATIVE_RUNTIME_OPTION.into(), "rust".into()),
            (LOCKED_NATIVE_RUNTIME_VERSION_OPTION.into(), runtime.into()),
            (LOCKED_NATIVE_REPLAY_OPTION.into(), "version-only".into()),
        ]));
        version
    }

    #[derive(Clone)]
    struct FixtureRunner {
        calls: Arc<Mutex<Vec<CommandSpec>>>,
        statuses: Arc<Mutex<Vec<i32>>>,
        forge_resolution: bool,
        expected_native_index: Option<String>,
    }

    impl FixtureRunner {
        fn new(statuses: impl IntoIterator<Item = i32>) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                statuses: Arc::new(Mutex::new(statuses.into_iter().collect())),
                forge_resolution: false,
                expected_native_index: None,
            }
        }

        fn forging_resolution(statuses: impl IntoIterator<Item = i32>) -> Self {
            Self {
                forge_resolution: true,
                ..Self::new(statuses)
            }
        }
    }

    #[cfg(windows)]
    struct LockedWorkspaceRunner {
        inner: FixtureRunner,
        locked: Mutex<Option<std::fs::File>>,
    }

    #[cfg(windows)]
    impl LockedWorkspaceRunner {
        fn new() -> Self {
            Self {
                inner: FixtureRunner::new([0]),
                locked: Mutex::new(None),
            }
        }
    }

    #[cfg(windows)]
    impl CommandRunner for LockedWorkspaceRunner {
        fn run_captured(&self, command: &CommandSpec, limits: CaptureLimits) -> CommandOutcome {
            let outcome = self.inner.run_captured(command, limits);
            let locked = command
                .working_directory()
                .unwrap()
                .join("home/AppData/Local/Microsoft/Windows/INetCache/IE/container.dat");
            std::fs::create_dir_all(locked.parent().unwrap()).unwrap();
            std::fs::write(&locked, b"cache").unwrap();
            use std::os::windows::fs::OpenOptionsExt;
            let handle = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(locked)
                .unwrap();
            *self.locked.lock().unwrap() = Some(handle);
            outcome
        }

        fn run_foreground(
            &self,
            _command: &CommandSpec,
        ) -> std::io::Result<std::process::ExitStatus> {
            unreachable!()
        }
    }

    impl CommandRunner for FixtureRunner {
        fn run_captured(&self, command: &CommandSpec, _limits: CaptureLimits) -> CommandOutcome {
            self.calls.lock().unwrap().push(command.clone());
            let stage = command.working_directory().unwrap();
            if let Some(index) = &self.expected_native_index {
                assert!(command.environment_is_cleared());
                let env = command.environment();
                let cargo_home =
                    PathBuf::from(env.get(std::ffi::OsStr::new("CARGO_HOME")).unwrap());
                assert_ne!(
                    cargo_home,
                    PathBuf::from(std::env::var_os("CARGO_HOME").unwrap())
                );
                let config = std::fs::read_to_string(cargo_home.join("config.toml")).unwrap();
                assert!(config.contains(index), "{config}");
                assert!(
                    config.contains("replace-with = \"osdk-mirror\""),
                    "{config}"
                );
                assert!(!cargo_home.join("credentials.toml").exists());
                assert!(!cargo_home.join("credentials").exists());
                assert!(!env
                    .keys()
                    .any(|key| key.to_string_lossy().contains("TOKEN")));
                assert!(command.arguments().iter().any(|arg| arg == "install"));
            }
            std::fs::create_dir_all(stage.join("bin")).unwrap();
            let code = self.statuses.lock().unwrap().remove(0);
            if code == 0 {
                write_executable(
                    &stage
                        .join("bin")
                        .join(if cfg!(windows) { "rg.exe" } else { "rg" }),
                    b"fixture binary",
                );
                if self.forge_resolution {
                    std::fs::write(stage.join(CARGO_RESOLUTION_FILE), b"{}").unwrap();
                }
            } else {
                std::fs::write(stage.join("partial"), b"provider partial").unwrap();
            }
            exited(code)
        }

        fn run_foreground(
            &self,
            _command: &CommandSpec,
        ) -> std::io::Result<std::process::ExitStatus> {
            unreachable!()
        }
    }

    #[cfg(unix)]
    fn exited(code: i32) -> CommandOutcome {
        use std::os::unix::process::ExitStatusExt;
        CommandOutcome::Exited {
            status: std::process::ExitStatus::from_raw(code << 8),
            output: CapturedOutput::default(),
        }
    }

    #[cfg(windows)]
    fn exited(code: i32) -> CommandOutcome {
        use std::os::windows::process::ExitStatusExt;
        CommandOutcome::Exited {
            status: std::process::ExitStatus::from_raw(code as u32),
            output: CapturedOutput::default(),
        }
    }

    #[test]
    fn factory_accepts_registry_and_canonical_git_ids() {
        assert_eq!(
            CargoPackageBackend::from_id("cargo:RipGrep").unwrap().id(),
            "cargo:ripgrep"
        );
        assert!(CargoPackageBackend::from_id("cargo:https://github.com/acme/tool.git").is_some());
        assert!(CargoPackageBackend::from_id("cargo:http://example.test/tool").is_none());
    }

    #[test]
    fn public_git_mirror_and_named_sparse_registry() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("config.toml"), "[source.crates-io]\nreplace-with='mirror'\n[source.mirror]\nregistry='https://mirrors.ustc.edu.cn/crates.io-index'\n").unwrap();
        let public = native_registry_index(temp.path(), "cargo:ripgrep");
        std::fs::write(temp.path().join("config.toml"), "[source.crates-io]\nreplace-with='corp'\n[registries.corp]\nindex='sparse+https://corp.example.test/index/'\n").unwrap();
        let named = native_registry_index(temp.path(), "cargo:ripgrep");
        assert!(public.unwrap().is_none());
        assert_eq!(
            named.unwrap().as_deref(),
            Some("sparse+https://corp.example.test/index/")
        );
    }

    #[test]
    fn managed_cargo_homes_restore_user_configuration() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        TEST_CARGO_HOME.with(|value| *value.borrow_mut() = None);
        let original = temp.path().join("personal-cargo");
        for managed in [
            ctx.dirs.cargo_home(),
            crate::cache::downstream_root(&ctx.dirs.cache).join("cargo"),
        ] {
            let home = user_cargo_home(&ctx, |name| match name {
                "CARGO_HOME" => Some(managed.clone().into_os_string()),
                "OSDK_ORIG_CARGO_HOME" => Some(original.clone().into_os_string()),
                _ => None,
            });
            assert_eq!(home, Some(original.clone()));
        }
        assert_eq!(
            user_cargo_home(&ctx, |name| (name == "CARGO_HOME")
                .then(|| original.clone().into_os_string())),
            Some(original)
        );
    }

    #[test]
    fn sparse_index_paths_cover_every_name_length_bucket() {
        assert_eq!(sparse_index_crate_path("A"), "1/a");
        assert_eq!(sparse_index_crate_path("Ab"), "2/ab");
        assert_eq!(sparse_index_crate_path("Abc"), "3/a/abc");
        assert_eq!(sparse_index_crate_path("Serde"), "se/rd/serde");
    }

    #[test]
    fn sparse_metadata_parser_filters_yanked_versions() {
        let metadata = parse_crate_metadata(
            b"{\"name\":\"demo\",\"vers\":\"2.0.0\",\"yanked\":true}\n{\"name\":\"demo\",\"vers\":\"1.0.0\",\"yanked\":false}\n",
        )
        .unwrap();
        assert_eq!(
            version_infos(&metadata)
                .into_iter()
                .map(|version| version.version)
                .collect::<Vec<_>>(),
            ["1.0.0"]
        );
    }

    #[test]
    fn selected_mirror_writes_private_cargo_source_replacement() {
        let temporary = tempfile::tempdir().unwrap();
        let mut version = ToolVersion::new("cargo:ripgrep", "14.1.1");
        version.options.insert(
            LOCKED_CARGO_INDEX_OPTION.into(),
            "sparse+https://mirror.example.test/index/".into(),
        );
        write_registry_replacement(temporary.path(), &version).unwrap();
        let config = std::fs::read_to_string(temporary.path().join("config.toml")).unwrap();
        assert!(config.contains("[source.crates-io]"));
        assert!(config.contains("replace-with = \"osdk-mirror\""));
        assert!(config.contains("registry = \"sparse+https://mirror.example.test/index/\""));
    }

    fn run_native_cargo_test_child(test: &str, marker: &str) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let cargo_home = temp.path().join("user-cargo");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&cargo_home).unwrap();
        // A decoy proves CARGO_HOME wins over the default ~/.cargo location.
        std::fs::create_dir(home.join(".cargo")).unwrap();
        std::fs::write(home.join(".cargo/config.toml"),
            "[source.crates-io]\nreplace-with='decoy'\n[source.decoy]\ngit='https://decoy.invalid/index'\n"
        ).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .env_clear()
            .args([
                "--exact",
                &format!("backend::cargo_package::tests::{test}"),
                "--nocapture",
            ])
            .current_dir(temp.path())
            .env(marker, "1")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("CARGO_HOME", &cargo_home)
            .env("RUSTUP_HOME", temp.path().join("rustup"))
            .env("CARGO_TARGET_DIR", temp.path().join("build"))
            .env("TMPDIR", temp.path())
            .env("TEMP", temp.path())
            .env("TMP", temp.path())
            .env("PATH", "")
            .env("CARGO_REGISTRIES_CORP_TOKEN", "must-not-forward");
        for (key, directory) in [
            ("OSDK_DATA_DIR", "data"),
            ("OSDK_CACHE_DIR", "cache"),
            ("OSDK_CONFIG_DIR", "config"),
            ("OSDK_STORE_DIR", "store"),
            ("OSDK_INSTALL_DIR", "installs"),
        ] {
            child.env(key, temp.path().join(directory));
        }
        #[cfg(windows)]
        for key in [
            "SystemRoot",
            "WINDIR",
            "WINEPREFIX",
            "WINELOADER",
            "WINESERVER",
            "WINEDEBUG",
        ] {
            if let Some(value) = std::env::var_os(key) {
                child.env(key, value);
            }
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("running 1 test") && stdout.contains("1 passed"),
            "{stdout}"
        );
        assert!(
            output.status.success(),
            "isolated Cargo test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn native_cargo_replacement_is_exclusive_and_reaches_the_isolated_provider() {
        const CHILD: &str = "OSDK_NATIVE_CARGO_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            run_native_cargo_test_child(
                "native_cargo_replacement_is_exclusive_and_reaches_the_isolated_provider",
                CHILD,
            );
            return;
        }
        let server = MetadataServer::start(vec![
            ("/private/config.json", "200 OK", r#"{"dl":"unused"}"#),
            ("/private/ri/pg/ripgrep", "200 OK", r#"{"vers":"14.1.1"}"#),
            ("/preferred/ri/pg/ripgrep", "200 OK", r#"{"vers":"99.0.0"}"#),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let user_cargo = PathBuf::from(std::env::var_os("CARGO_HOME").unwrap());
        let index = format!("sparse+{}/private/", server.base_url);
        std::fs::write(
            user_cargo.join("config.toml"),
            format!(
                "[source.crates-io]\nreplace-with = 'corp'\n[source.corp]\nregistry = '{index}'"
            ),
        )
        .unwrap();
        std::fs::write(
            user_cargo.join("credentials.toml"),
            "[registries.corp]\ntoken = 'private-token'",
        )
        .unwrap();

        let mut ctx = context(temp.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        configure_registry_sources(&mut ctx, &backend, &server.base_url);
        assert_eq!(
            backend.list_remote_versions(&ctx).await.unwrap()[0].version,
            "14.1.1"
        );
        let mut resolved = backend
            .resolve_version(&ctx, &ToolRequest::parse("cargo:ripgrep").unwrap())
            .await
            .unwrap();
        assert_eq!(resolved.options[LOCKED_CARGO_INDEX_OPTION], index);
        assert_eq!(
            server.requests(),
            [
                "/private/config.json",
                "/private/ri/pg/ripgrep",
                "/private/config.json",
                "/private/ri/pg/ripgrep",
            ]
        );

        managed_rust(&ctx, "1.91.1");
        resolved
            .options
            .insert(LOCKED_NATIVE_RUNTIME_OPTION.into(), "rust".into());
        resolved
            .options
            .insert(LOCKED_NATIVE_RUNTIME_VERSION_OPTION.into(), "1.91.1".into());
        write_executable(
            &ctx.dirs
                .cargo_home()
                .join("bin")
                .join(format!("cargo-binstall{}", ctx.platform.os.exe_suffix())),
            b"binstall",
        );
        assert!(!backend.binstall_eligible(&ctx, &resolved));
        let runner = FixtureRunner {
            expected_native_index: Some(index),
            ..FixtureRunner::new([0])
        };
        backend
            .install_with_runner(&ctx, &resolved, &runner)
            .await
            .unwrap();
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert_eq!(
            server.requests(),
            [
                "/private/config.json",
                "/private/ri/pg/ripgrep",
                "/private/config.json",
                "/private/ri/pg/ripgrep",
            ]
        );
        let lifecycle = backend.lifecycle(&ctx, &resolved).unwrap();
        let receipt = native_tool::load_receipt(lifecycle.install_root()).unwrap();
        assert_eq!(receipt.provider, NativeToolProvider::CargoInstall);
    }

    #[tokio::test]
    async fn no_native_cargo_replacement_preserves_configured_registry_fallback() {
        const CHILD: &str = "OSDK_NO_NATIVE_CARGO_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            run_native_cargo_test_child(
                "no_native_cargo_replacement_preserves_configured_registry_fallback",
                CHILD,
            );
            return;
        }
        let server = MetadataServer::start(vec![
            ("/preferred/ri/pg/ripgrep", "404 Not Found", ""),
            ("/fallback/ri/pg/ripgrep", "200 OK", r#"{"vers":"14.1.1"}"#),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let user_cargo = PathBuf::from(std::env::var_os("CARGO_HOME").unwrap());
        let defaults = backend
            .sources_from_cargo_home(&ctx, backend.default_sources(), Some(&user_cargo))
            .unwrap();
        assert_eq!(
            defaults
                .iter()
                .map(|source| source.id.as_str())
                .collect::<Vec<_>>(),
            ["crates-io", "rsproxy"]
        );
        configure_registry_sources(&mut ctx, &backend, &server.base_url);
        assert_eq!(
            backend.list_remote_versions(&ctx).await.unwrap()[0].version,
            "14.1.1"
        );
        assert_eq!(
            server.requests(),
            ["/preferred/ri/pg/ripgrep", "/fallback/ri/pg/ripgrep"]
        );
    }

    #[tokio::test]
    async fn native_cargo_rejects_git_and_authenticated_replacements() {
        let temp = tempfile::tempdir().unwrap();
        let user_cargo = temp.path().join("user-cargo");
        std::fs::create_dir(&user_cargo).unwrap();
        let config = user_cargo.join("config");
        for source in [
            "git = 'https://example.test/index'",
            "registry = 'sparse+https://name:secret@example.test/'",
        ] {
            std::fs::write(
                &config,
                format!("[source.crates-io]\nreplace-with = 'corp'\n[source.corp]\n{source}"),
            )
            .unwrap();
            let error = native_registry_index(&user_cargo, "cargo:ripgrep")
                .unwrap_err()
                .to_string();
            assert!(error.contains("[sources]"), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
        let server = MetadataServer::start(vec![(
            "/config.json",
            "200 OK",
            r#"{"auth-required":true,"dl":"unused"}"#,
        )]);
        let source = Source::mirror(NATIVE_CARGO_SOURCE, &server.base_url, 0)
            .with_index(&format!("sparse+{}/", server.base_url));
        let ctx = context(temp.path(), false);
        let error = check_native_registry(&ctx, "cargo:ripgrep", &source)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("requires authentication"), "{error}");
        assert!(error.contains("[sources]"), "{error}");
        assert_eq!(server.requests(), ["/config.json"]);
    }

    #[test]
    fn public_sparse_registry_identity_is_exact() {
        for index in [CRATES_IO_SPARSE_INDEX, RSPROXY_SPARSE_INDEX] {
            assert!(is_public_sparse_registry(index));
        }
        for index in [
            "sparse+https://index.crates.io/private/",
            "sparse+https://index.crates.io.example.test/",
            "sparse+https://rsproxy.cn/private/",
            "sparse+https://mirror.example.test/index/",
        ] {
            assert!(!is_public_sparse_registry(index), "{index}");
        }
    }

    #[tokio::test]
    async fn locked_public_indexes_keep_their_identity_with_another_native_mirror() {
        for index in [CRATES_IO_SPARSE_INDEX, RSPROXY_SPARSE_INDEX] {
            let temp = tempfile::tempdir().unwrap();
            let mut ctx = context(temp.path(), false);
            let home = temp.path().join("user-cargo");
            std::fs::create_dir(&home).unwrap();
            std::fs::write(home.join("config.toml"),
                "[source.crates-io]\nreplace-with='other'\n[source.other]\nregistry='sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/'\n").unwrap();
            let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
            let mut request = ToolRequest::parse("cargo:ripgrep@14.1.1").unwrap();
            request.options = version(&backend, "1.91.1").options;
            request
                .options
                .insert(LOCKED_CARGO_INDEX_OPTION.into(), index.into());
            let resolved = backend.resolve_version(&ctx, &request).await.unwrap();
            assert_eq!(resolved.options[LOCKED_CARGO_INDEX_OPTION], index);
            managed_rust(&ctx, "1.91.1");
            let runner = FixtureRunner::new([0]);
            backend
                .install_with_runner(&ctx, &resolved, &runner)
                .await
                .unwrap();
            backend.ensure_post_install(&ctx, &resolved).unwrap();
            let lifecycle = backend.lifecycle(&ctx, &resolved).unwrap();
            let receipt = load_resolution(lifecycle.install_root()).unwrap();
            assert_eq!(receipt.source, index);
            ctx.config.settings.offline = true;
            backend.ensure_post_install(&ctx, &resolved).unwrap();
            backend
                .install_with_runner(&ctx, &resolved, &runner)
                .await
                .unwrap();
            assert_eq!(runner.calls.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn locked_private_index_requires_matching_local_configuration() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), true);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let mut request = ToolRequest::parse("cargo:ripgrep@14.1.1").unwrap();
        let index = "sparse+https://corp.example.test/index/";
        request
            .options
            .insert(LOCKED_CARGO_INDEX_OPTION.into(), index.into());
        assert!(backend
            .resolve_version(&ctx, &request)
            .await
            .unwrap_err()
            .to_string()
            .contains("not configured"));
        let mut version = ToolVersion::new(backend.id(), "14.1.1");
        version.options = request.options.clone();
        assert!(backend.ensure_post_install(&ctx, &version).is_err());
        let home = temp.path().join("user-cargo");
        std::fs::create_dir_all(&home).unwrap();
        for (configured, success) in [
            (index, true),
            ("sparse+https://other.example.test/index/", false),
        ] {
            std::fs::write(home.join("config.toml"), format!("[source.crates-io]\nreplace-with='corp'\n[registries.corp]\nindex='{configured}'\n")).unwrap();
            assert_eq!(
                backend.resolve_version(&ctx, &request).await.is_ok(),
                success
            );
            assert_eq!(backend.ensure_post_install(&ctx, &version).is_ok(), success);
        }
    }

    #[tokio::test]
    async fn exact_registry_resolution_is_network_free_and_records_replay() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), true);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let request = ToolRequest::parse("cargo:ripgrep@14.1.1").unwrap();
        let resolved = backend.resolve_version(&ctx, &request).await.unwrap();
        assert_eq!(resolved.version, "14.1.1");
        assert_eq!(
            resolved.options[LOCKED_NATIVE_REPLAY_OPTION],
            "version-only"
        );
        assert_eq!(
            resolved.options[LOCKED_CARGO_INDEX_OPTION],
            "sparse+https://index.crates.io/"
        );
    }

    #[tokio::test]
    async fn online_exact_registry_resolution_requires_non_yanked_metadata_evidence() {
        let server = MetadataServer::start(vec![
            ("/preferred/ri/pg/ripgrep", "503 Service Unavailable", ""),
            ("/fallback/ri/pg/ripgrep", "503 Service Unavailable", ""),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let (preferred, _) = configure_registry_sources(&mut ctx, &backend, &server.base_url);
        write_crate_metadata_cache(
            &ctx,
            &preferred,
            "ripgrep",
            b"{\"name\":\"ripgrep\",\"vers\":\"14.1.1\",\"yanked\":false}\n{\"name\":\"ripgrep\",\"vers\":\"14.1.0\",\"yanked\":true}\n",
        );

        let exact = backend
            .resolve_version(&ctx, &ToolRequest::parse("cargo:ripgrep@14.1.1").unwrap())
            .await
            .unwrap();
        assert_eq!(exact.version, "14.1.1");
        assert_eq!(
            exact.options[LOCKED_CARGO_INDEX_OPTION],
            format!("sparse+{}/preferred/", server.base_url)
        );

        for missing in ["14.1.0", "99.0.0"] {
            let error = backend
                .resolve_version(
                    &ctx,
                    &ToolRequest::parse(&format!("cargo:ripgrep@{missing}")).unwrap(),
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains("missing or yanked"), "{error}");
        }
        assert_eq!(
            server.requests(),
            vec![
                "/preferred/ri/pg/ripgrep",
                "/fallback/ri/pg/ripgrep",
                "/preferred/ri/pg/ripgrep",
                "/fallback/ri/pg/ripgrep",
                "/preferred/ri/pg/ripgrep",
                "/fallback/ri/pg/ripgrep",
            ]
        );
    }

    #[tokio::test]
    async fn exact_resolution_rejects_metadata_only_source_when_artifact_is_missing() {
        let artifact_server = MetadataServer::start(vec![
            ("/preferred/ripgrep/14.1.1/download", "404 Not Found", ""),
            ("/fallback/ripgrep/14.1.1/download", "200 OK", "crate bytes"),
        ]);
        let checksum = "11".repeat(32);
        let metadata = format!(
            "{{\"name\":\"ripgrep\",\"vers\":\"14.1.1\",\"yanked\":false,\"cksum\":\"{checksum}\"}}\n"
        );
        let server = MetadataServer::start_owned(vec![
            (
                "/preferred/ri/pg/ripgrep".into(),
                "200 OK".into(),
                metadata.clone(),
            ),
            (
                "/preferred/config.json".into(),
                "200 OK".into(),
                format!("{{\"dl\":\"{}/preferred\"}}", artifact_server.base_url),
            ),
            ("/fallback/ri/pg/ripgrep".into(), "200 OK".into(), metadata),
            (
                "/fallback/config.json".into(),
                "200 OK".into(),
                format!("{{\"dl\":\"{}/fallback\"}}", artifact_server.base_url),
            ),
        ]);
        let temporary = tempfile::tempdir().unwrap();
        let mut ctx = context(temporary.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        configure_registry_sources(&mut ctx, &backend, &server.base_url);

        let resolved = backend
            .resolve_version(&ctx, &ToolRequest::parse("cargo:ripgrep@14.1.1").unwrap())
            .await
            .unwrap();

        assert_eq!(
            resolved.options[LOCKED_CARGO_INDEX_OPTION],
            format!("sparse+{}/fallback/", server.base_url)
        );
        assert_eq!(
            artifact_server.requests(),
            [
                "/preferred/ripgrep/14.1.1/download",
                "/fallback/ripgrep/14.1.1/download",
            ]
        );
    }

    #[tokio::test]
    async fn latest_live_fallback_beats_preferred_stale_metadata() {
        let server = MetadataServer::start(vec![
            ("/preferred/ri/pg/ripgrep", "503 Service Unavailable", ""),
            (
                "/fallback/ri/pg/ripgrep",
                "200 OK",
                "{\"name\":\"ripgrep\",\"vers\":\"14.1.1\",\"yanked\":false}\n",
            ),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let (preferred, _) = configure_registry_sources(&mut ctx, &backend, &server.base_url);
        write_crate_metadata_cache(
            &ctx,
            &preferred,
            "ripgrep",
            b"{\"name\":\"ripgrep\",\"vers\":\"99.0.0\",\"yanked\":false}\n",
        );

        let resolved = backend
            .resolve_version(&ctx, &ToolRequest::parse("cargo:ripgrep@latest").unwrap())
            .await
            .unwrap();

        assert_eq!(resolved.version, "14.1.1");
        assert_eq!(
            resolved.options[LOCKED_CARGO_INDEX_OPTION],
            format!("sparse+{}/fallback/", server.base_url)
        );
        assert_eq!(
            server.requests(),
            vec!["/preferred/ri/pg/ripgrep", "/fallback/ri/pg/ripgrep"]
        );
    }

    #[tokio::test]
    async fn exact_live_fallback_yank_state_beats_preferred_stale_metadata() {
        let server = MetadataServer::start(vec![
            ("/preferred/ri/pg/ripgrep", "503 Service Unavailable", ""),
            (
                "/fallback/ri/pg/ripgrep",
                "200 OK",
                "{\"name\":\"ripgrep\",\"vers\":\"14.1.1\",\"yanked\":true}\n",
            ),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let (preferred, _) = configure_registry_sources(&mut ctx, &backend, &server.base_url);
        write_crate_metadata_cache(
            &ctx,
            &preferred,
            "ripgrep",
            b"{\"name\":\"ripgrep\",\"vers\":\"14.1.1\",\"yanked\":false}\n",
        );

        let error = backend
            .resolve_version(&ctx, &ToolRequest::parse("cargo:ripgrep@14.1.1").unwrap())
            .await
            .unwrap_err();

        assert!(error.to_string().contains("missing or yanked"), "{error}");
        assert_eq!(
            server.requests(),
            vec!["/preferred/ri/pg/ripgrep", "/fallback/ri/pg/ripgrep"]
        );
    }

    #[tokio::test]
    async fn stale_fallback_preserves_the_cached_sources_index() {
        let server = MetadataServer::start(vec![
            ("/preferred/ri/pg/ripgrep", "503 Service Unavailable", ""),
            ("/fallback/ri/pg/ripgrep", "503 Service Unavailable", ""),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path(), false);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let (preferred, fallback) =
            configure_registry_sources(&mut ctx, &backend, &server.base_url);
        write_crate_metadata_cache(&ctx, &preferred, "ripgrep", b"invalid json");
        write_crate_metadata_cache(
            &ctx,
            &fallback,
            "ripgrep",
            b"{\"name\":\"ripgrep\",\"vers\":\"13.0.0\",\"yanked\":false}\n",
        );

        let resolved = backend
            .resolve_version(&ctx, &ToolRequest::parse("cargo:ripgrep@latest").unwrap())
            .await
            .unwrap();

        assert_eq!(resolved.version, "13.0.0");
        assert_eq!(
            resolved.options[LOCKED_CARGO_INDEX_OPTION],
            format!("sparse+{}/fallback/", server.base_url)
        );
        assert_eq!(
            server.requests(),
            vec!["/preferred/ri/pg/ripgrep", "/fallback/ri/pg/ripgrep"]
        );
    }

    #[tokio::test]
    async fn reconstructed_invalid_cargo_selector_is_rejected_before_provider_work() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), true);
        let backend =
            CargoPackageBackend::from_id("cargo:https://github.com/acme/tool.git").unwrap();
        let request = ToolRequest {
            backend: backend.id().into(),
            spec: VersionSpec::Prefix("branch:bad..ref".into()),
            options: BTreeMap::new(),
        };
        assert!(backend.resolve_version(&ctx, &request).await.is_err());
    }

    #[test]
    fn git_replay_classifies_full_revisions_and_floating_refs_honestly() {
        let backend =
            CargoPackageBackend::from_id("cargo:https://github.com/acme/tool.git").unwrap();
        assert_eq!(
            backend.replay("rev:0123456789abcdef0123456789abcdef01234567"),
            "immutable-revision"
        );
        assert_eq!(backend.replay("branch:main"), "floating-ref");
        assert_eq!(backend.replay("tag:v1.0.0"), "floating-ref");
    }

    #[test]
    fn provider_path_keeps_system_helpers_but_filters_managed_proxies() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        let toolchain = temp.path().join("toolchain/bin");
        let system = temp.path().join("system/bin");
        let inherited = std::env::join_paths([
            ctx.dirs.shims(),
            ctx.dirs.cargo_home().join("bin"),
            system.clone(),
            toolchain.clone(),
            system.clone(),
        ])
        .unwrap();
        let actual = sanitized_provider_path(&ctx, &toolchain, Some(inherited)).unwrap();
        assert_eq!(
            std::env::split_paths(&actual).collect::<Vec<_>>(),
            vec![toolchain, system]
        );
    }

    #[test]
    fn case_distinct_git_urls_have_distinct_identity_roots_and_locks() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        let upper = CargoPackageBackend::from_id("cargo:https://github.com/Acme/tool.git").unwrap();
        let lower = CargoPackageBackend::from_id("cargo:https://github.com/acme/tool.git").unwrap();
        let mut upper_version = version(&upper, "1.91.1");
        upper_version.version = "rev:0123456789abcdef0123456789abcdef01234567".into();
        upper_version.options.insert(
            LOCKED_NATIVE_REPLAY_OPTION.into(),
            "immutable-revision".into(),
        );
        let mut lower_version = version(&lower, "1.91.1");
        lower_version.version = upper_version.version.clone();
        lower_version.options.insert(
            LOCKED_NATIVE_REPLAY_OPTION.into(),
            "immutable-revision".into(),
        );
        let upper = upper.lifecycle(&ctx, &upper_version).unwrap();
        let lower = lower.lifecycle(&ctx, &lower_version).unwrap();
        assert_ne!(upper.identity().install_id, lower.identity().install_id);
        assert_ne!(upper.install_root(), lower.install_root());
        assert_ne!(upper.lock_path(), lower.lock_path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn successful_install_publishes_when_workspace_cache_is_still_locked() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let mut selected = version(&backend, "1.91.1");
        selected.options.insert("features".into(), "pcre2".into());
        let runner = LockedWorkspaceRunner::new();

        backend
            .install_with_runner(&ctx, &selected, &runner)
            .await
            .unwrap();

        let lifecycle = backend.lifecycle(&ctx, &selected).unwrap();
        assert!(lifecycle.install_root().join("bin/rg.exe").is_file());
        assert!(!lifecycle.install_root().join("home").exists());
        assert!(!lifecycle.install_root().join("target").exists());
    }

    #[test]
    fn explicit_source_reuse_compares_the_exact_registry_identity() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), true);
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let tv = ToolVersion::new(backend.id(), "1.2.3");
        let mut identity = InstallIdentity::new(
            backend.id(),
            "1.2.3",
            ctx.platform.to_string(),
            crate::tool::InstallScope::Isolated,
            &tv.options,
            Vec::new(),
            BTreeMap::new(),
        )
        .unwrap();
        let source =
            Source::official("crates-io", "https://crates.io/").with_index(CRATES_IO_SPARSE_INDEX);
        assert!(!backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
        identity
            .materials
            .insert("registry-index".into(), RSPROXY_SPARSE_INDEX.into());
        assert!(!backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
        identity
            .materials
            .insert("registry-index".into(), CRATES_IO_SPARSE_INDEX.into());
        assert!(backend
            .install_matches_source(&ctx, &tv, temp.path(), &identity, &source)
            .unwrap());
    }

    #[tokio::test]
    async fn binstall_success_uses_controlled_binary_and_isolated_environment() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        let binstall = ctx
            .dirs
            .cargo_home()
            .join("bin")
            .join(format!("cargo-binstall{}", ctx.platform.os.exe_suffix()));
        write_executable(&binstall, b"binstall");
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let version = version(&backend, "1.91.1");
        let runner = FixtureRunner::new([0]);

        backend
            .install_with_runner(&ctx, &version, &runner)
            .await
            .unwrap();

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.program(), binstall);
        assert!(call.environment_is_cleared());
        assert!(call.arguments().iter().any(|argument| argument == "--root"));
        let args = call
            .arguments()
            .iter()
            .map(|argument| argument.to_string_lossy())
            .collect::<Vec<_>>();
        assert!(args
            .windows(2)
            .any(|pair| { pair == ["--disable-strategies", "compile,quick-install"] }));
        assert!(args
            .iter()
            .any(|argument| argument == "--no-discover-github-token"));
        for name in ["HOME", "CARGO_HOME", "CARGO_TARGET_DIR", "RUSTC"] {
            assert!(call.environment().contains_key(std::ffi::OsStr::new(name)));
        }
        #[cfg(windows)]
        for name in [
            "SystemRoot",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
        ] {
            if std::env::var_os(name).is_some() {
                assert!(
                    call.environment().contains_key(std::ffi::OsStr::new(name)),
                    "cleared Cargo environment must restore {name}"
                );
            }
        }
        assert_eq!(
            std::env::split_paths(
                call.environment()
                    .get(std::ffi::OsStr::new("PATH"))
                    .unwrap()
            )
            .next()
            .unwrap(),
            backend.toolchain_bins(&ctx, &version.options).unwrap().0
        );
        let lifecycle = backend.lifecycle(&ctx, &version).unwrap();
        let receipt = native_tool::load_receipt(lifecycle.install_root()).unwrap();
        assert_eq!(receipt.provider, NativeToolProvider::CargoBinstall);
    }

    #[tokio::test]
    async fn git_selector_build_directory_avoids_encoded_stage_and_is_cleaned() {
        for exit_code in [0, 1] {
            let temp = tempfile::tempdir().unwrap();
            let ctx = context(temp.path(), false);
            managed_rust(&ctx, "1.91.1");
            let backend =
                CargoPackageBackend::from_id("cargo:https://github.com/acme/tool.git").unwrap();
            let mut selected = version(&backend, "1.91.1");
            selected.version = "tag:v1.2.3".into();
            let runner = FixtureRunner::new([exit_code]);
            let result = backend.install_with_runner(&ctx, &selected, &runner).await;
            assert_eq!(result.is_ok(), exit_code == 0);
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let stage = calls[0].working_directory().unwrap();
            assert!(stage.to_string_lossy().contains('%'));
            let target =
                PathBuf::from(&calls[0].environment()[std::ffi::OsStr::new("CARGO_TARGET_DIR")]);
            assert!(
                !target.starts_with(stage),
                "LLVM treats percent signs in output paths as temporary-name placeholders"
            );
            assert!(!target.to_string_lossy().contains('%'));
            assert!(
                !target.exists(),
                "build scratch must be cleaned on success and failure"
            );
        }
    }

    #[tokio::test]
    async fn exit_94_resets_partial_output_then_falls_back_once() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        write_executable(
            &ctx.dirs
                .cargo_home()
                .join("bin")
                .join(format!("cargo-binstall{}", ctx.platform.os.exe_suffix())),
            b"binstall",
        );
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let version = version(&backend, "1.91.1");
        let runner = FixtureRunner::new([94, 0]);

        backend
            .install_with_runner(&ctx, &version, &runner)
            .await
            .unwrap();

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_ne!(
            calls[0].working_directory(),
            calls[1].working_directory(),
            "fallback must use a fresh stage so late provider writes cannot race with it"
        );
        drop(calls);
        let lifecycle = backend.lifecycle(&ctx, &version).unwrap();
        assert!(!lifecycle.install_root().join("partial").exists());
        let receipt = native_tool::load_receipt(lifecycle.install_root()).unwrap();
        assert_eq!(receipt.provider, NativeToolProvider::CargoInstall);
    }

    #[tokio::test]
    async fn non_94_binstall_failure_is_terminal_and_does_not_publish() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        write_executable(
            &ctx.dirs
                .cargo_home()
                .join("bin")
                .join(format!("cargo-binstall{}", ctx.platform.os.exe_suffix())),
            b"binstall",
        );
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let version = version(&backend, "1.91.1");
        let runner = FixtureRunner::new([1]);
        let error = backend
            .install_with_runner(&ctx, &version, &runner)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cargo-binstall"));
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert!(!backend
            .lifecycle(&ctx, &version)
            .unwrap()
            .install_root()
            .exists());
    }

    #[tokio::test]
    async fn provider_cannot_forge_cargo_resolution_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let mut selected = version(&backend, "1.91.1");
        selected.options.insert("features".into(), "pcre2".into());
        let error = backend
            .install_with_runner(&ctx, &selected, &FixtureRunner::forging_resolution([0]))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("reserved metadata path"));
        assert!(!backend
            .lifecycle(&ctx, &selected)
            .unwrap()
            .install_root()
            .exists());
    }

    #[tokio::test]
    async fn source_options_skip_binstall_and_complete_installs_are_reused() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        write_executable(
            &ctx.dirs
                .cargo_home()
                .join("bin")
                .join(format!("cargo-binstall{}", ctx.platform.os.exe_suffix())),
            b"binstall",
        );
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let mut version = version(&backend, "1.91.1");
        version.options.insert("features".into(), "pcre2".into());
        let runner = FixtureRunner::new([0]);
        backend
            .install_with_runner(&ctx, &version, &runner)
            .await
            .unwrap();
        let cargo = backend.toolchain_bins(&ctx, &version.options).unwrap().1;
        assert_eq!(
            runner.calls.lock().unwrap()[0].program().to_string_lossy(),
            cargo.to_string_lossy()
        );

        let no_calls = FixtureRunner::new([]);
        backend
            .install_with_runner(&ctx, &version, &no_calls)
            .await
            .unwrap();
        assert!(no_calls.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn offline_reuses_complete_install_but_rejects_cold_install() {
        let temp = tempfile::tempdir().unwrap();
        let online = context(temp.path(), false);
        managed_rust(&online, "1.91.1");
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let selected = version(&backend, "1.91.1");
        backend
            .install_with_runner(&online, &selected, &FixtureRunner::new([0]))
            .await
            .unwrap();

        let offline = context(temp.path(), true);
        backend
            .install_with_runner(&offline, &selected, &FixtureRunner::new([]))
            .await
            .unwrap();

        let other = CargoPackageBackend::from_id("cargo:fd-find").unwrap();
        let cold = version(&other, "1.91.1");
        let error = other
            .install_with_runner(&offline, &cold, &FixtureRunner::new([]))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("offline Cargo install"));
    }

    #[tokio::test]
    async fn unlocked_restart_finds_nondefault_registry_install_without_aliasing_sources() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path(), false);
        managed_rust(&ctx, "1.91.1");
        let backend = CargoPackageBackend::from_id("cargo:ripgrep").unwrap();
        let mut installed = version(&backend, "1.91.1");
        installed.options.insert(
            LOCKED_CARGO_INDEX_OPTION.into(),
            "sparse+https://rsproxy.cn/index/".into(),
        );
        backend
            .install_with_runner(&ctx, &installed, &FixtureRunner::new([0]))
            .await
            .unwrap();

        let mut unlocked = installed.clone();
        unlocked.options.remove(LOCKED_CARGO_INDEX_OPTION);
        assert!(
            backend
                .dynamic_install_identity(&ctx, &unlocked)
                .unwrap()
                .is_none(),
            "runtime metadata without the selected registry is not a complete replay identity; \
             treating it as locked computes the wrong install root instead of discovering the \
             matching installed registry identity"
        );
        assert_eq!(
            backend.bin_names(&ctx, &unlocked).unwrap(),
            vec!["rg".to_string()]
        );

        assert!(
            backend
                .dynamic_install_identity(&ctx, &installed)
                .unwrap()
                .is_some(),
            "runtime plus registry metadata must remain a deterministic replay identity"
        );
        let mut locked_other = unlocked;
        locked_other.options.insert(
            LOCKED_CARGO_INDEX_OPTION.into(),
            "sparse+https://index.crates.io/".into(),
        );
        assert!(backend.bin_paths(&ctx, &locked_other).unwrap().is_empty());
    }
}
