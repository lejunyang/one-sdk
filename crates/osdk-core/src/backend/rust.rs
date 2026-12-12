//! Rust backend: delegates to rustup (installing rustup into a self-contained
//! home if absent), driving it with the fastest mirror as RUSTUP_DIST_SERVER.
//! This is the hybrid strategy: reuse the official manager for the complex
//! channel/component/target matrix rather than reimplementing it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;

use crate::backend::{Backend, Ctx, InstallCtx};
use crate::error::{Error, Result};
use crate::pipeline::{self, HashAlgo};
use crate::process;
use crate::source::Source;
use crate::version::{ToolVersion, VersionInfo};

pub struct RustBackend;

impl RustBackend {
    /// Env for driving rustup within osdk's self-contained homes + mirror.
    /// `source` is the chosen dist server (fastest under auto, or the pin).
    ///
    /// The mirror variables are always written, even when no source is
    /// selected. rustup reads `RUSTUP_DIST_SERVER` / `RUSTUP_UPDATE_ROOT` from
    /// the ambient environment, and osdk's own activation exports neither, so
    /// leaving them untouched let a shell-level mirror (a user's profile, CI, or
    /// a previous `rustup` setup) silently outrank the source osdk had
    /// selected. Writing the empty string restores rustup's built-in default
    /// rather than passing an invalid host, because rustup treats an empty value
    /// as unset.
    fn rustup_env(ctx: &Ctx, source: Option<&Source>) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert(
            "RUSTUP_HOME".to_string(),
            ctx.dirs.rustup_home().display().to_string(),
        );
        env.insert(
            "CARGO_HOME".to_string(),
            ctx.dirs.cargo_home().display().to_string(),
        );
        let dist_server = source.map(|src| src.download_url.clone());
        let update_root = source.and_then(|src| src.index_url.clone());
        env.insert(
            "RUSTUP_DIST_SERVER".to_string(),
            dist_server.unwrap_or_default(),
        );
        env.insert(
            "RUSTUP_UPDATE_ROOT".to_string(),
            update_root.unwrap_or_default(),
        );
        env
    }

    fn rustup_bin(dirs: &crate::dirs::Dirs, platform: crate::platform::Platform) -> PathBuf {
        dirs.cargo_home()
            .join("bin")
            .join(format!("rustup{}", platform.os.exe_suffix()))
    }

    /// Whether osdk's self-contained rustup has been installed.
    pub fn isolated_rustup_present(ctx: &Ctx) -> bool {
        Self::rustup_bin(&ctx.dirs, ctx.platform).is_file()
    }

    /// Run the managed rustup with osdk's homes and `source` as the mirror.
    ///
    /// `source` is the already-selected source, so callers that can add or
    /// update components drive the same mirror the install path would use. Pass
    /// `None` only for operations that never reach the network (local state
    /// queries, uninstall); the mirror variables are still overwritten so an
    /// ambient value cannot take over.
    pub fn run_rustup(
        ctx: &Ctx,
        args: &[&str],
        cwd: Option<&std::path::Path>,
        source: Option<&Source>,
    ) -> Result<std::process::Output> {
        let rustup = Self::rustup_bin(&ctx.dirs, ctx.platform);
        if !rustup.is_file() {
            return Err(Error::other(format!(
                "osdk-managed rustup is missing at {}; run `osdk install rust` \
                 first. `osdk rust` manages only toolchains installed by osdk \
                 and never drives a rustup already on your PATH",
                rustup.display()
            )));
        }
        let env = Self::rustup_env(ctx, source);
        process::output(&rustup.display().to_string(), args, &env, cwd)
    }

    /// Run a rustup operation that may download distribution artifacts, trying
    /// every ranked dist server until the complete rustup command succeeds.
    ///
    /// The generic source probe intentionally measures a stable-channel
    /// manifest. A mirror can pass that probe while lacking an exact historical
    /// toolchain, component, or target, so the command itself is the only
    /// authoritative target-level check.
    pub fn run_rustup_with_source_fallback(
        ctx: &Ctx,
        args: &[&str],
        cwd: Option<&std::path::Path>,
        sources: &[Source],
    ) -> Result<std::process::Output> {
        if sources.is_empty() {
            return Self::run_rustup(ctx, args, cwd, None);
        }

        let mut last_error = None;
        for (index, source) in sources.iter().enumerate() {
            tracing::info!(
                source = %source.id,
                dist = %source.download_url,
                "{}",
                crate::i18n::tr("log.rustup_dist_server")
            );
            match Self::run_rustup(ctx, args, cwd, Some(source)) {
                Ok(output) => return Ok(output),
                // rustup rejected its own arguments (`rust@99`: "invalid
                // toolchain name") before contacting any server. Every mirror
                // would print the same usage error, so stop at the first.
                Err(error) if is_rustup_usage_error(&error) => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        source = %source.id,
                        attempt = index + 1,
                        total = sources.len(),
                        "{}",
                        crate::i18n::trf(
                            "log.download_failover",
                            &[("err", &error.to_string())]
                        )
                    );
                    last_error = Some(error);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
            tool: "rust".to_string(),
            tried: sources.len(),
        }))
    }

    pub fn reconcile_markers(ctx: &Ctx) -> Result<(usize, usize)> {
        let toolchains = ctx.dirs.rustup_home().join("toolchains");
        let marker_root = ctx.dirs.installs.join("rust");
        crate::dirs::create_dir_all(&marker_root)?;
        let mut created = 0usize;
        let mut removed = 0usize;
        let mut actual = std::collections::BTreeSet::new();
        if toolchains.is_dir() {
            for entry in
                std::fs::read_dir(&toolchains).map_err(|error| Error::io(&toolchains, error))?
            {
                let entry = entry.map_err(|error| Error::io(&toolchains, error))?;
                let file_type = entry
                    .file_type()
                    .map_err(|error| Error::io(entry.path(), error))?;
                if !file_type.is_dir() && !file_type.is_symlink() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                actual.insert(name.clone());
                let marker = marker_root.join(&name);
                if !marker.join(".osdk-complete").is_file() {
                    crate::dirs::create_dir_all(&marker)?;
                    std::fs::write(marker.join(".osdk-complete"), b"")
                        .map_err(|error| Error::io(marker.join(".osdk-complete"), error))?;
                    created += 1;
                }
            }
        }
        if marker_root.is_dir() {
            for entry in
                std::fs::read_dir(&marker_root).map_err(|error| Error::io(&marker_root, error))?
            {
                let entry = entry.map_err(|error| Error::io(&marker_root, error))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || actual.contains(&name) {
                    continue;
                }
                if entry.path().is_dir() {
                    std::fs::remove_dir_all(entry.path())
                        .map_err(|error| Error::io(entry.path(), error))?;
                    removed += 1;
                }
            }
        }
        Ok((created, removed))
    }

    pub fn record_linked_toolchain(ctx: &Ctx, name: &str, path: &std::path::Path) -> Result<()> {
        let marker = ctx.dirs.install_path("rust", name);
        crate::dirs::create_dir_all(&marker)?;
        let canonical = dunce::canonicalize(path).map_err(|error| Error::io(path, error))?;
        std::fs::write(marker.join(".osdk-linked"), canonical.display().to_string())
            .map_err(|error| Error::io(marker.join(".osdk-linked"), error))?;
        std::fs::write(marker.join(".osdk-complete"), b"")
            .map_err(|error| Error::io(marker.join(".osdk-complete"), error))
    }

    pub fn linked_path(ctx: &Ctx, name: &str) -> Option<PathBuf> {
        let marker = ctx.dirs.install_path("rust", name).join(".osdk-linked");
        let value = std::fs::read_to_string(marker).ok()?;
        let path = PathBuf::from(value.trim());
        path.is_dir().then_some(path)
    }

    /// A completion marker alone does not make the selected toolchain runnable.
    pub fn toolchain_root_exists(ctx: &Ctx, name: &str) -> bool {
        Self::installed_toolchain_root(ctx, name).is_some()
    }

    fn installed_toolchain_root(ctx: &Ctx, name: &str) -> Option<PathBuf> {
        Self::linked_path(ctx, name)
            .or_else(|| Self::exact_toolchain_dir_for_dirs(&ctx.dirs, ctx.platform, name))
    }

    /// Completion marker directories of ordinary registrations whose rustup
    /// toolchain resolves to the same physical root as `root`.
    ///
    /// Linked registrations keep their literal name as their identity, so a
    /// `.osdk-linked` marker excludes them even when its linked directory has
    /// vanished. The snapshot must be taken while the root still exists: once
    /// rustup has uninstalled it, the markers have nothing left to resolve.
    fn ordinary_markers_for_root(ctx: &Ctx, root: &std::path::Path) -> Result<Vec<PathBuf>> {
        let marker_root = ctx.dirs.installs.join("rust");
        let mut markers = Vec::new();
        let Ok(entries) = std::fs::read_dir(&marker_root) else {
            return Ok(markers);
        };
        for entry in entries {
            let entry = entry.map_err(|error| Error::io(&marker_root, error))?;
            let marker = entry.path();
            if !marker.is_dir() || !marker.join(".osdk-complete").is_file() {
                continue;
            }
            // Linked toolchains are removed through their own registration,
            // never as a side effect of uninstalling a shared ordinary root.
            if marker.join(".osdk-linked").exists() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(registered_root) =
                Self::exact_toolchain_dir_for_dirs(&ctx.dirs, ctx.platform, &name)
            else {
                continue;
            };
            if same_file::is_same_file(&registered_root, root).unwrap_or(false) {
                markers.push(marker);
            }
        }
        Ok(markers)
    }

    /// Find the registered managed toolchain that rustup resolves for `requested`.
    ///
    /// Rustup accepts a channel, a short target name, or a fully qualified
    /// target name for the same host toolchain. osdk keeps the name the user
    /// installed as the durable registration, so compare their resolved roots
    /// before returning that registration. Linked toolchains deliberately stay
    /// literal: their registered name is their identity.
    pub(crate) fn matching_managed_registration(
        ctx: &Ctx,
        requested: &str,
        installed: &[String],
    ) -> Option<String> {
        if let Some(registered) = crate::version::installed_registration_name(requested, installed)
        {
            return Self::toolchain_root_exists(ctx, registered).then(|| registered.to_owned());
        }
        let requested_root =
            Self::exact_toolchain_dir_for_dirs(&ctx.dirs, ctx.platform, requested)?;
        installed.iter().find_map(|registered| {
            if Self::linked_path(ctx, registered).is_some() {
                return None;
            }
            let root = Self::exact_toolchain_dir_for_dirs(&ctx.dirs, ctx.platform, registered)?;
            same_file::is_same_file(&requested_root, root)
                .ok()
                .filter(|same| *same)
                .map(|_| registered.clone())
        })
    }

    /// Check the actual toolchain and the additions requested for this install.
    #[cfg(feature = "install")]
    pub fn install_is_satisfied(ctx: &Ctx, tv: &ToolVersion) -> bool {
        let rustc = format!("rustc{}", ctx.platform.os.exe_suffix());
        Self::installed_toolchain_root(ctx, &tv.version).is_some_and(|root| {
            root.join("bin").join(rustc).is_file() && rustup_additions_installed(&root, tv)
        })
    }

    /// The host rustup uses to expand bare channels and version numbers.
    pub(crate) fn rustup_host(
        dirs: &crate::dirs::Dirs,
        platform: crate::platform::Platform,
    ) -> String {
        #[derive(serde::Deserialize)]
        struct HostSettings {
            #[serde(alias = "default_host_triple")]
            default_host_tuple: Option<String>,
        }

        std::fs::read_to_string(dirs.rustup_home().join("settings.toml"))
            .ok()
            .and_then(|text| toml::from_str::<HostSettings>(&text).ok())
            .and_then(|settings| settings.default_host_tuple)
            .unwrap_or_else(|| platform.llvm_triple())
    }

    /// Ensure rustup is installed into osdk's isolated cargo home.
    async fn ensure_rustup(ctx: &Ctx, sources: &[Source]) -> Result<PathBuf> {
        let local = Self::rustup_bin(&ctx.dirs, ctx.platform);
        if local.exists() {
            return Ok(local);
        }
        let file_name = format!("rustup-init{}", ctx.platform.os.exe_suffix());
        let triple = ctx.platform.llvm_triple();
        let cached = ctx
            .dirs
            .downloads()
            .join("rustup")
            .join(&triple)
            .join(&file_name);
        if ctx.config.settings.offline && !cached.exists() {
            return Err(Error::other(
                "offline rustup bootstrap cache miss (install rust once without --offline)",
            ));
        }
        let mut last_err = None;

        for source in sources {
            let update_root = source
                .index_url
                .clone()
                .unwrap_or_else(|| crate::http::join_url(&source.download_url, "rustup"));
            let url = crate::http::join_url(&update_root, &format!("dist/{triple}/{file_name}"));
            let checksum_url = format!("{url}.sha256");
            let checksum = match crate::http::get_cached_text(ctx, &checksum_url).await {
                Ok(body) => match pipeline::verify::parse_sha256_token(&body) {
                    Some(checksum) => checksum,
                    None => {
                        last_err = Some(Error::other(format!(
                            "invalid rustup-init checksum from {checksum_url}"
                        )));
                        continue;
                    }
                },
                Err(error) => {
                    last_err = Some(error);
                    continue;
                }
            };
            match pipeline::download::download(
                &ctx.client,
                &url,
                &cached,
                "rustup-init",
                ctx.show_progress,
            )
            .await
            {
                Ok(()) => {
                    if let Err(error) = pipeline::verify::verify_file(
                        &cached,
                        &checksum,
                        HashAlgo::Sha256,
                        &file_name,
                    ) {
                        let _ = std::fs::remove_file(&cached);
                        last_err = Some(error);
                        continue;
                    }
                }
                Err(error) => {
                    last_err = Some(error);
                    continue;
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let permissions = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(&cached, permissions)
                    .map_err(|error| Error::io(&cached, error))?;
            }
            let env = Self::rustup_env(ctx, Some(source));
            process::run(
                &cached.display().to_string(),
                &[
                    "-y",
                    "--no-modify-path",
                    "--profile",
                    "minimal",
                    "--default-toolchain",
                    "none",
                ],
                &env,
                None,
            )?;
            if local.exists() {
                return Ok(local);
            }
            last_err = Some(Error::other(format!(
                "rustup-init completed but {} was not created",
                local.display()
            )));
        }

        Err(last_err.unwrap_or_else(|| Error::NoUsableSource {
            tool: "rust".to_string(),
            tried: sources.len(),
        }))
    }
}

#[async_trait]
impl Backend for RustBackend {
    fn id(&self) -> &str {
        "rust"
    }

    fn aliases(&self) -> &[&str] {
        &["rustup"]
    }

    fn default_sources(&self) -> Vec<Source> {
        vec![
            Source::official("official", "https://static.rust-lang.org")
                .with_index("https://static.rust-lang.org/rustup"),
            Source::mirror("rsproxy", "https://rsproxy.cn", 5)
                .with_index("https://rsproxy.cn/rustup"),
            Source::mirror("tuna", "https://mirrors.tuna.tsinghua.edu.cn/rustup", 10)
                .with_index("https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup"),
        ]
    }

    fn probe_url(&self, _ctx: &Ctx, source: &Source) -> Option<String> {
        // The stable channel manifest is a good representative object.
        Some(crate::http::join_url(
            &source.download_url,
            "dist/channel-rust-stable.toml",
        ))
    }

    fn env_mirror(&self) -> Option<crate::source::env::EnvMirror<'static>> {
        // rustup splits the dist server (toolchains, components, targets) from
        // the update root (rustup itself), matching our download/index split.
        Some(crate::source::env::EnvMirror {
            download: &["RUSTUP_DIST_SERVER"],
            index: &["RUSTUP_UPDATE_ROOT"],
        })
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, _ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        // rustup resolves channels/versions itself; we surface the common
        // channels plus let exact versions pass through resolve_version.
        Ok(vec![
            VersionInfo::stable("stable"),
            VersionInfo::stable("beta"),
            VersionInfo::stable("nightly"),
        ])
    }

    #[cfg(feature = "install")]
    async fn resolve_version(
        &self,
        _ctx: &Ctx,
        req: &crate::version::ToolRequest,
    ) -> Result<ToolVersion> {
        use crate::version::VersionSpec;
        // Pass channels/versions straight through to rustup.
        let version = match &req.spec {
            VersionSpec::Latest => "stable".to_string(),
            VersionSpec::Exact(v) => v.clone(),
            // A pin is passed through verbatim like any other selector: rustup's
            // own channel names are the vocabulary here, and osdk does not
            // enumerate them, so there is nothing to match a pin against.
            VersionSpec::Pinned(v) => v.clone(),
            VersionSpec::Prefix(p) => p.clone(),
            VersionSpec::Range(requirement) => requirement.clone(),
            VersionSpec::Lts(_) => "stable".to_string(),
            VersionSpec::System => "stable".to_string(),
        };
        let mut tv = ToolVersion::new(self.id(), version);
        tv.options = req.options.clone();
        Ok(tv)
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ictx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let ctx = ictx.ctx;
        let rustc = format!("rustc{}", ctx.platform.os.exe_suffix());
        let installed_root = Self::installed_toolchain_root(ctx, &tv.version);
        let compiler_exists = installed_root
            .as_ref()
            .is_some_and(|root| root.join("bin").join(&rustc).is_file());
        let satisfied = Self::install_is_satisfied(ctx, tv);
        if ctx.config.settings.offline && !satisfied {
            return Err(Error::other(format!(
                "offline rust toolchain cache miss for {}",
                tv.version
            )));
        }

        if !satisfied || !Self::isolated_rustup_present(ctx) {
            let sources = crate::source::select::ranked_source_list(ctx, self).await?;
            Self::ensure_rustup(ctx, &sources).await?;
            if !satisfied {
                let result = if compiler_exists {
                    let root = installed_root.as_ref().expect("compiler root was checked");
                    let mut result = Ok(());
                    'additions: for (key, kind) in
                        [("components", "component"), ("targets", "target")]
                    {
                        for value in missing_rustup_additions(root, tv, key) {
                            let args = [kind, "add", value, "--toolchain", &tv.version];
                            if let Err(error) =
                                Self::run_rustup_with_source_fallback(ctx, &args, None, &sources)
                            {
                                result = Err(error);
                                break 'additions;
                            }
                        }
                    }
                    result
                } else {
                    let profile = tv.options.get("profile").map_or("default", String::as_str);
                    let mut args = vec!["toolchain", "install", &tv.version, "--profile", profile];
                    for (key, flag) in [("components", "--component"), ("targets", "--target")] {
                        for value in rustup_additions(tv, key) {
                            args.extend([flag, value]);
                        }
                    }
                    Self::run_rustup_with_source_fallback(ctx, &args, None, &sources).map(drop)
                };
                // rustup can fail while linking proxies at the end. Only accept
                // that outcome after the compiler and all requested additions exist.
                if !Self::install_is_satisfied(ctx, tv) {
                    result?;
                    return Err(Error::other(format!(
                        "rustup did not install {} with all requested components and targets",
                        tv.version
                    )));
                }
                if let Err(error) = result {
                    tracing::debug!(%error, "rustup reported an error after materializing the requested toolchain");
                }
            }
        }

        // Record the install so list_installed/bin_paths work: rustup manages
        // toolchains under RUSTUP_HOME/toolchains/<name>. We create a marker
        // dir under our installs tree pointing at that toolchain.
        let install_dir = ctx.dirs.install_path(self.id(), &tv.version);
        crate::dirs::create_dir_all(&install_dir)?;
        std::fs::write(install_dir.join(".osdk-complete"), b"")
            .map_err(|e| Error::io(install_dir.join(".osdk-complete"), e))?;
        Ok(())
    }

    #[cfg(feature = "install")]
    async fn uninstall(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        let named_marker = ctx.dirs.install_path(self.id(), &tv.version);
        let toolchain_dir = Self::toolchain_dir(ctx, &tv.version);
        // Snapshot the ordinary registrations sharing this physical root before
        // rustup removes it: afterwards the markers can no longer resolve their
        // toolchain and would survive as phantom entries that `list` still
        // advertises while every shim reports the tool missing. A single root
        // can carry several registrations (`stable`, `stable-gnu`, the full
        // host name) when later installs only add components or targets.
        //
        // Linked registrations keep their literal name as their identity, so
        // they never take part in a shared-root sweep.
        let is_linked = named_marker.join(".osdk-linked").exists();
        let mut markers_to_remove = if !is_linked && toolchain_dir.exists() {
            Self::ordinary_markers_for_root(ctx, &toolchain_dir)?
        } else {
            Vec::new()
        };
        if toolchain_dir.exists() {
            let rustup = Self::rustup_bin(&ctx.dirs, ctx.platform);
            if !rustup.exists() {
                return Err(Error::other(format!(
                    "cannot uninstall rust toolchain {}: isolated rustup is missing",
                    tv.version
                )));
            }
            let env = Self::rustup_env(ctx, None);
            // A failed rustup uninstall keeps every registration in place.
            process::run(
                &rustup.display().to_string(),
                &["toolchain", "uninstall", &tv.version],
                &env,
                None,
            )?;
        }
        // The named marker always goes, even when it has no completion marker
        // (an interrupted install) or is a linked registration whose directory
        // has already vanished.
        if !markers_to_remove
            .iter()
            .any(|marker| marker == &named_marker)
        {
            markers_to_remove.push(named_marker);
        }
        for marker in markers_to_remove {
            if marker.exists() {
                std::fs::remove_dir_all(&marker).map_err(|error| Error::io(&marker, error))?;
            }
        }
        Ok(())
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        if let Some(linked) = Self::linked_path(ctx, &tv.version) {
            return Ok(vec![linked.join("bin"), ctx.dirs.cargo_home().join("bin")]);
        }
        // rustup toolchain bins live at RUSTUP_HOME/toolchains/<name>/bin.
        let toolchain_dir = Self::toolchain_dir(ctx, &tv.version);
        Ok(vec![
            toolchain_dir.join("bin"),
            ctx.dirs.cargo_home().join("bin"),
        ])
    }

    fn exec_env(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<BTreeMap<String, String>> {
        let mut env = BTreeMap::new();
        env.insert(
            "RUSTUP_HOME".to_string(),
            ctx.dirs.rustup_home().display().to_string(),
        );
        env.insert(
            "CARGO_HOME".to_string(),
            ctx.dirs.cargo_home().display().to_string(),
        );
        // rustup proxies must use the selected toolchain, including when they
        // borrow Cargo for a custom toolchain that supplies only rustc.
        env.insert("RUSTUP_TOOLCHAIN".to_string(), tv.version.clone());
        Ok(env)
    }

    fn declared_bin_names(&self) -> Vec<String> {
        RUSTUP_PROXIES
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        // Cargo-installed applications are global commands, not Rust tools.
        // Only toolchain binaries and rustup proxies require a Rust selection.
        // Optional proxies are only published when present in this installation.
        let mut names: std::collections::BTreeSet<_> =
            ["rustc", "cargo", "rustup", "clippy-driver", "rustfmt"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        let paths = self.bin_paths(ctx, tv)?;
        names.extend(crate::backend::bin_names_in_dirs(&paths[..1]));
        let cargo_bin = ctx.dirs.cargo_home().join("bin");
        names.extend(
            crate::backend::bin_names_in_dirs(std::slice::from_ref(&cargo_bin))
                .into_iter()
                .filter(|name| is_rustup_proxy(&cargo_bin, name)),
        );
        Ok(names.into_iter().collect())
    }

    fn idiomatic_files(&self) -> &[&str] {
        &["rust-toolchain.toml", "rust-toolchain"]
    }
}

#[cfg(feature = "install")]
fn rustup_additions<'a>(tv: &'a ToolVersion, key: &str) -> impl Iterator<Item = &'a str> {
    tv.options
        .get(key)
        .into_iter()
        .flat_map(|value| value.split(',').filter(|part| !part.is_empty()))
}

#[cfg(feature = "install")]
fn rustup_additions_installed(root: &std::path::Path, tv: &ToolVersion) -> bool {
    missing_rustup_additions(root, tv, "components").is_empty()
        && missing_rustup_additions(root, tv, "targets").is_empty()
}

#[cfg(feature = "install")]
fn missing_rustup_additions<'a>(
    root: &std::path::Path,
    tv: &'a ToolVersion,
    key: &str,
) -> Vec<&'a str> {
    #[derive(serde::Deserialize)]
    struct Component {
        pkg: String,
        target: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Installed {
        components: Vec<Component>,
    }
    #[derive(serde::Deserialize)]
    struct Manifest {
        renames: BTreeMap<String, Rename>,
    }
    #[derive(serde::Deserialize)]
    struct Rename {
        to: String,
    }

    // rustup records installed packages (including target-specific rust-std)
    // here. Reading its local inventory also works when downloads are disabled.
    let rustlib = root.join("lib/rustlib");
    let Some(installed) = std::fs::read_to_string(rustlib.join("multirust-config.toml"))
        .ok()
        .and_then(|text| toml::from_str::<Installed>(&text).ok())
    else {
        return rustup_additions(tv, key).collect();
    };
    let installed = installed.components;
    let contains_package = |name: &str| installed.iter().any(|part| part.pkg == name);
    if key == "targets" {
        return rustup_additions(tv, key)
            .filter(|target| {
                !installed
                    .iter()
                    .any(|part| part.pkg == "rust-std" && part.target.as_deref() == Some(*target))
            })
            .collect();
    }
    // The public name (e.g. rustfmt) may differ from the package rustup records
    // (rustfmt-preview). Read the renames from this toolchain's own manifest.
    let renames = std::fs::read_to_string(rustlib.join("multirust-channel-manifest.toml"))
        .ok()
        .and_then(|text| toml::from_str::<Manifest>(&text).ok())
        .map(|manifest| manifest.renames)
        .unwrap_or_default();
    rustup_additions(tv, key)
        .filter(|name| {
            !contains_package(name)
                && !renames
                    .get(*name)
                    .is_some_and(|rename| contains_package(&rename.to))
        })
        .collect()
}

const RUSTUP_PROXIES: &[&str] = &[
    "rustc",
    "rustdoc",
    "cargo",
    "rustup",
    "rust-lldb",
    "rust-gdb",
    "rust-gdbgui",
    "rls",
    "cargo-clippy",
    "clippy-driver",
    "cargo-miri",
    "rustfmt",
    "cargo-fmt",
    "rust-analyzer",
];

pub(crate) fn is_rustup_proxy(bin: &std::path::Path, name: &str) -> bool {
    let suffix = std::env::consts::EXE_SUFFIX;
    RUSTUP_PROXIES.contains(&name)
        || same_file::is_same_file(
            bin.join(format!("{name}{suffix}")),
            bin.join(format!("rustup{suffix}")),
        )
        .unwrap_or(false)
}

impl RustBackend {
    pub(crate) fn toolchain_dir(ctx: &Ctx, version: &str) -> PathBuf {
        Self::exact_toolchain_dir_for_dirs(&ctx.dirs, ctx.platform, version)
            .unwrap_or_else(|| ctx.dirs.rustup_home().join("toolchains").join(version))
    }

    /// Resolve the directory rustup would use, including abbreviated targets.
    pub(crate) fn exact_toolchain_dir_for_dirs(
        dirs: &crate::dirs::Dirs,
        platform: crate::platform::Platform,
        version: &str,
    ) -> Option<PathBuf> {
        let toolchains = dirs.rustup_home().join("toolchains");
        let exact = toolchains.join(version);
        if exact.is_dir() {
            return Some(exact);
        }
        if matches!(version, "stable" | "beta" | "nightly")
            || crate::version::is_rust_release_version(version)
        {
            let host = Self::rustup_host(dirs, platform);
            let directory = toolchains.join(format!("{version}-{host}"));
            if directory.is_dir() {
                return Some(directory);
            }
        }
        // Rustup owns partial target syntax and older two-part release spellings.
        // The lookup can only report an existing compiler.
        if !version.contains('-') && version.split('.').count() != 2 {
            return None;
        }
        let output = process::output(
            &Self::rustup_bin(dirs, platform).display().to_string(),
            &["which", "--toolchain", version, "rustc"],
            &BTreeMap::from([
                (
                    "RUSTUP_HOME".to_owned(),
                    dirs.rustup_home().display().to_string(),
                ),
                (
                    "CARGO_HOME".to_owned(),
                    dirs.cargo_home().display().to_string(),
                ),
                ("RUSTUP_TOOLCHAIN".to_owned(), version.to_owned()),
                ("RUSTUP_AUTO_INSTALL".to_owned(), "0".to_owned()),
            ]),
            None,
        )
        .ok()?;
        let executable = std::path::Path::new(std::str::from_utf8(&output.stdout).ok()?.trim());
        executable
            .parent()?
            .parent()
            .filter(|_| executable.is_file())
            .map(std::path::Path::to_path_buf)
    }
}

/// Whether a failed rustup run is clap rejecting its command line.
///
/// clap ends every usage error with this trailer; network and mirror failures
/// never do, so they keep failing over to the next dist server.
fn is_rustup_usage_error(error: &Error) -> bool {
    error
        .to_string()
        .contains("For more information, try '--help'")
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_rustup_usage_errors_stop_the_dist_server_failover() {
        use super::*;
        let usage = Error::other(
            "external command `rustup toolchain install 99` failed with status exit code: 1:\n\
             error: invalid value '99' for '[TOOLCHAIN]...': invalid toolchain name: '99'\n\n\
             For more information, try '--help'.\n",
        );
        assert!(is_rustup_usage_error(&usage));
        let network = Error::other(
            "external command `rustup toolchain install 1.80.0` failed with status exit code: 1:\n\
             error: could not download file from 'https://mirror.invalid/dist/channel-rust-1.80.0.toml.sha256'",
        );
        assert!(!is_rustup_usage_error(&network));
    }

    #[cfg(unix)]
    #[test]
    fn a_rustup_usage_error_is_not_retried_on_other_dist_servers() {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let rustup = dirs.cargo_home().join("bin/rustup");
        let log = temp.path().join("calls.log");
        std::fs::create_dir_all(rustup.parent().unwrap()).unwrap();
        std::fs::write(
            &rustup,
            format!(
                "#!/bin/sh\necho call >> '{}'\nprintf \"error: invalid value '99'\n\nFor more information, try '--help'.\n\" >&2\nexit 1\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ctx = Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };
        let sources = vec![
            Source::mirror("first", "https://first.invalid", 0),
            Source::official("second", "https://second.invalid"),
        ];

        let error = RustBackend::run_rustup_with_source_fallback(
            &ctx,
            &["toolchain", "install", "99"],
            None,
            &sources,
        )
        .unwrap_err();

        assert!(error.to_string().contains("invalid value"), "{error}");
        assert_eq!(std::fs::read_to_string(log).unwrap(), "call\n");
    }

    #[cfg(unix)]
    #[test]
    fn downloading_command_falls_back_across_ranked_dist_servers() {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let rustup = dirs.cargo_home().join("bin/rustup");
        let log = temp.path().join("sources.log");
        std::fs::create_dir_all(rustup.parent().unwrap()).unwrap();
        std::fs::write(
            &rustup,
            format!(
                "#!/bin/sh\nprintf '%s|%s\\n' \"$RUSTUP_DIST_SERVER\" \"$RUSTUP_UPDATE_ROOT\" >> '{}'\nif [ \"$RUSTUP_DIST_SERVER\" = 'https://missing.invalid' ]; then printf 'target missing\\n' >&2; exit 1; fi\nprintf 'installed\\n'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ctx = Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };
        let sources = vec![
            Source::mirror("missing", "https://missing.invalid", 0)
                .with_index("https://missing.invalid/rustup"),
            Source::official("working", "https://working.invalid")
                .with_index("https://working.invalid/rustup"),
        ];

        let output = RustBackend::run_rustup_with_source_fallback(
            &ctx,
            &["target", "add", "wasm32-wasip2"],
            None,
            &sources,
        )
        .unwrap();

        assert_eq!(String::from_utf8(output.stdout).unwrap(), "installed\n");
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            "https://missing.invalid|https://missing.invalid/rustup\nhttps://working.invalid|https://working.invalid/rustup\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uninstall_delegates_to_isolated_rustup() {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let log = temp.path().join("rustup.log");
        let rustup = dirs.cargo_home().join("bin/rustup");
        std::fs::create_dir_all(rustup.parent().unwrap()).unwrap();
        std::fs::write(
            &rustup,
            format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(dirs.rustup_home().join("toolchains/stable/bin")).unwrap();
        let marker = dirs.install_path("rust", "stable");
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), b"").unwrap();

        let ctx = Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };
        RustBackend
            .uninstall(&ctx, &ToolVersion::new("rust", "stable"))
            .await
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            "toolchain uninstall stable"
        );
        assert!(!marker.exists());
    }

    #[test]
    fn bin_names_cover_core_launchers_and_discovered_executables() {
        use super::*;

        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let platform = crate::platform::Platform::current();
        let exe = platform.os.exe_suffix();
        #[cfg(unix)]
        fn make_executable(path: &std::path::Path) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        fn make_executable(_path: &std::path::Path) {}
        let touch = |path: std::path::PathBuf| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            make_executable(&path);
        };
        // The toolchain bin ships rustc/rustdoc, while the isolated cargo bin
        // holds a rustup proxy and a CLI that was added via `cargo install`.
        let toolchain_bin = dirs.rustup_home().join("toolchains/1.98.0/bin");
        touch(toolchain_bin.join(format!("rustc{exe}")));
        touch(toolchain_bin.join(format!("rustdoc{exe}")));
        let cargo_bin = dirs.cargo_home().join("bin");
        touch(cargo_bin.join(format!("rustup{exe}")));
        touch(cargo_bin.join(format!("cargo-tauri{exe}")));

        let ctx = Ctx {
            dirs: dirs.clone(),
            platform,
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };
        std::fs::hard_link(
            cargo_bin.join(format!("rustup{exe}")),
            cargo_bin.join(format!("future-rustup-proxy{exe}")),
        )
        .unwrap();
        let names = RustBackend
            .bin_names(&ctx, &ToolVersion::new("rust", "1.98.0"))
            .unwrap();
        assert!(!names.contains(&"cargo-tauri".to_string()));
        assert!(names.contains(&"future-rustup-proxy".to_string()));
        for expected in [
            "rustc",
            "cargo",
            "rustup",
            "clippy-driver",
            "rustfmt",
            "rustdoc",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "missing {expected}: {names:?}"
            );
        }
    }

    /// rustup reads the mirror from its environment, and osdk exports neither
    /// variable during activation. So the delegate env must always define both:
    /// omitting them let an ambient mirror outrank the selected source, and
    /// pointed the managed toolchain at a host osdk never chose.
    #[test]
    fn delegate_env_always_overrides_the_ambient_mirror() {
        use super::*;

        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let ctx = Ctx {
            dirs: dirs.clone(),
            platform: crate::platform::Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            show_progress: false,
        };

        // A selected source reaches rustup verbatim.
        let source = Source::mirror("rsproxy", "https://rsproxy.cn", 5)
            .with_index("https://rsproxy.cn/rustup");
        let selected = RustBackend::rustup_env(&ctx, Some(&source));
        assert_eq!(
            selected.get("RUSTUP_DIST_SERVER").map(String::as_str),
            Some("https://rsproxy.cn")
        );
        assert_eq!(
            selected.get("RUSTUP_UPDATE_ROOT").map(String::as_str),
            Some("https://rsproxy.cn/rustup")
        );

        // Without a source both keys are still written, so an inherited value
        // cannot survive. Empty means "use rustup's default", not an invalid
        // host: `process::run` applies these on top of the inherited env, so a
        // missing key would leave the ambient one in place.
        let unset = RustBackend::rustup_env(&ctx, None);
        assert_eq!(
            unset.get("RUSTUP_DIST_SERVER").map(String::as_str),
            Some("")
        );
        assert_eq!(
            unset.get("RUSTUP_UPDATE_ROOT").map(String::as_str),
            Some("")
        );

        // A source without an index still neutralizes the ambient update root.
        let no_index = Source::mirror("bare", "https://example.invalid", 5);
        let partial = RustBackend::rustup_env(&ctx, Some(&no_index));
        assert_eq!(
            partial.get("RUSTUP_DIST_SERVER").map(String::as_str),
            Some("https://example.invalid")
        );
        assert_eq!(
            partial.get("RUSTUP_UPDATE_ROOT").map(String::as_str),
            Some("")
        );
    }
}
