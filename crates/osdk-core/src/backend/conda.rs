//! Conda packages addressed as `conda:<package>`.
//!
//! A conda package is not a self-contained archive. It declares versioned
//! dependencies (`clang` on linux-64 is a 30 KB metapackage whose real content
//! lives in a closure of ~12 packages, 40 MB and counting), so installing one
//! means solving that closure first. That is why this backend carries a SAT
//! solver while every other archive backend does not.
//!
//! Solving and unpacking are behind the `install` feature: those are CLI
//! concerns and the shim must never link a solver. The module itself is not
//! gated, because the shim still has to *route* `conda:clang` to this backend
//! before it can dispatch `clang`; gating the whole module made every conda
//! shim fail with "no backend provides". What the shim needs -- `from_id`,
//! `list_installed`, `bin_paths`, `bin_names` -- touches no rattler type.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;

use crate::backend::{Backend, Ctx, InstallCtx};
use crate::dirs::{Dirs, InstallLocator};
use crate::error::{Error, Result};
use crate::inventory::{DynamicToolBin, DynamicToolManifest};
use crate::platform::{Arch, Os, Platform};
use crate::source::Source;
use crate::tool::{InstallIdentity, InstallScope};
use crate::version::{ToolVersion, VersionInfo};

#[cfg(feature = "install")]
mod channel_config;
#[cfg(feature = "install")]
use channel_config::NativeChannels;

/// The channel used when a definition does not name one.
pub const DEFAULT_CHANNEL: &str = "conda-forge";
const CHANNEL_RECEIPT: &str = ".osdk-conda-channels.json";

/// Upstream channel host. Mirrors below serve the same layout under a prefix.
const UPSTREAM_BASE: &str = "https://conda.anaconda.org";

/// Well-known mirrors of the anaconda.org channels.
///
/// These are the same `Source` records every other backend uses, so
/// `osdk source list/test/pin` works here without a second mechanism. They are
/// defaults, not policy: a user overrides them with `osdk source`.
///
/// They deliberately rank *behind* upstream, which is the opposite of what a
/// latency measurement alone would suggest, because latency is not what
/// dominates this backend. Only upstream publishes CEP-16 sharded repodata; the
/// mirrors serve whole-subdir `repodata.json` files. Measured from Beijing on
/// `conda:clang`:
///
/// | source            | list time | repodata cached |
/// |-------------------|-----------|-----------------|
/// | upstream (shards) |     1.8 s |          1.6 MB |
/// | mirror (full)     |    27.6 s |        445.9 MB |
///
/// The mirrors are genuinely faster per byte (4.5 vs 3.4 MB/s for bulk
/// transfers), but that 1.3x cannot pay for 278x the bytes. They stay in the
/// list as failover for when upstream is unreachable, which is the case they
/// actually help with.
///
/// Every entry was verified to serve `<channel>/noarch/repodata.json.zst`.
/// SJTU is deliberately absent: it refuses connections on `mirror.sjtu.edu.cn`
/// and its `mirrors.sjtug.sjtu.edu.cn` host 404s for anaconda paths, so listing
/// it would only spend a probe timeout before failing over.
const MIRRORS: &[(&str, &str, i32)] = &[
    (
        "tuna",
        "https://mirrors.tuna.tsinghua.edu.cn/anaconda/cloud",
        10,
    ),
    ("bfsu", "https://mirrors.bfsu.edu.cn/anaconda/cloud", 20),
    ("nju", "https://mirror.nju.edu.cn/anaconda/cloud", 30),
];

/// A conda "subdir" — the platform key a channel is partitioned by.
///
/// Conda's own spelling, not osdk's: `win-64`, not `windows-x64`. Only the
/// subdirs conda-forge actually builds for are mapped; anything else has no
/// packages and would produce a confusing empty solve rather than a clear
/// "unsupported platform".
pub fn subdir_for(platform: Platform) -> Option<&'static str> {
    match (platform.os, platform.arch) {
        (Os::Linux, Arch::X64) => Some("linux-64"),
        (Os::Linux, Arch::Arm64) => Some("linux-aarch64"),
        (Os::Macos, Arch::X64) => Some("osx-64"),
        (Os::Macos, Arch::Arm64) => Some("osx-arm64"),
        (Os::Windows, Arch::X64) => Some("win-64"),
        // conda-forge added win-arm64 and it is a real subdir with its own
        // repodata, carrying clang, python and ripgrep among others. Whether a
        // *particular* package has a build there is for the solver to answer,
        // not for this mapping to pre-judge.
        (Os::Windows, Arch::Arm64) => Some("win-arm64"),
        // No 32-bit builds: conda-forge dropped win-32 and never had linux-32.
        _ => None,
    }
}

/// A channel reference: either a plain name resolved against a base, or an
/// absolute URL for a channel that lives somewhere else entirely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRef {
    name: String,
}

impl ChannelRef {
    /// Parse one channel token.
    ///
    /// Names are validated rather than passed through because a channel name
    /// becomes a URL path segment; `..` or a scheme here would redirect the
    /// download somewhere the user did not ask for.
    pub fn parse(value: &str) -> Result<Self> {
        let name = value.trim();
        if name.is_empty() {
            return Err(Error::config("conda channel name must not be empty"));
        }
        if name.len() > 128 {
            return Err(Error::config("conda channel name is too long"));
        }
        if name == "." || name == ".." {
            return Err(Error::config(format!(
                "invalid conda channel name `{name}`"
            )));
        }
        let valid = name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            return Err(Error::config(format!(
                "invalid conda channel name `{name}`; expected a plain channel \
                 name such as `conda-forge` or `nvidia`"
            )));
        }
        Ok(Self {
            name: name.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Parse the `channels` option into an ordered, de-duplicated list.
///
/// Order is meaningful: it is the channel priority the solver uses, so
/// `nvidia,conda-forge` and `conda-forge,nvidia` can legitimately resolve to
/// different packages. De-duplication keeps the first occurrence for that
/// reason.
///
/// Multiple channels exist because single-channel solving cannot express real
/// toolchains: `cuda-toolkit` has no `win-64` build on conda-forge and must
/// come from `nvidia`, while its dependencies still come from conda-forge.
pub fn parse_channels(value: &str) -> Result<Vec<ChannelRef>> {
    let mut out: Vec<ChannelRef> = Vec::new();
    for token in value.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let channel = ChannelRef::parse(token)?;
        if !out.iter().any(|existing| existing.name == channel.name) {
            out.push(channel);
        }
    }
    if out.is_empty() {
        return Err(Error::config(
            "conda option `channels` must name at least one channel",
        ));
    }
    if out.len() > 8 {
        return Err(Error::config(
            "conda option `channels` accepts at most 8 channels",
        ));
    }
    Ok(out)
}

/// A stable digest of the exact package set a solve produced.
///
/// A conda prefix has no single artifact: it is the materialization of N
/// packages, each with its own URL and sha256. The dynamic install contract
/// still wants one `artifact-file` / `artifact-checksum` pair to bind the
/// install root to what was actually installed, so the closure is folded into
/// one digest. Two solves that produced different builds -- a different channel
/// order, or the same version rebuilt upstream -- hash differently and land in
/// different install roots instead of silently overwriting each other.
///
/// Package URL and digest are both included, so a channel cannot serve
/// different bytes under a name that already hashed.
#[cfg(feature = "install")]
fn closure_digest(records: &[rattler_conda_types::RepoDataRecord]) -> String {
    // Sort so solver iteration order cannot change the digest of an identical
    // package set.
    let mut lines: Vec<String> = records
        .iter()
        .map(|record| {
            format!(
                "{}\u{1f}{}",
                record.url,
                record
                    .package_record
                    .sha256
                    .map(hex::encode)
                    .unwrap_or_default()
            )
        })
        .collect();
    lines.sort();
    let mut hasher = blake3::Hasher::new_derive_key("osdk-conda-closure-v1");
    for line in &lines {
        hasher.update(&(line.len() as u64).to_le_bytes());
        hasher.update(line.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// Identity materials describing the solved closure behind a prefix.
#[cfg(feature = "install")]
fn conda_artifact_materials(digest: &str, package_count: usize) -> BTreeMap<String, String> {
    BTreeMap::from([
        // Not a real file: a conda install has no single archive. The name
        // records what the prefix was built from so a receipt cannot be
        // mistaken for a single-artifact one.
        (
            "artifact-file".into(),
            format!("conda-closure-{package_count}.json"),
        ),
        ("artifact-checksum".into(), format!("blake3:{digest}")),
    ])
}

/// The locator for a prefix built from an already-solved closure.
#[cfg(feature = "install")]
fn conda_install_locator(
    ctx: &Ctx,
    backend_id: &str,
    tv: &ToolVersion,
    records: &[rattler_conda_types::RepoDataRecord],
) -> Result<InstallLocator> {
    let digest = closure_digest(records);
    let identity = InstallIdentity::new(
        backend_id,
        &tv.version,
        ctx.platform.to_string(),
        InstallScope::Isolated,
        &tv.options,
        Vec::new(),
        conda_artifact_materials(&digest, records.len()),
    )?;
    InstallLocator::new(&ctx.dirs, identity)
}

/// Find the installed prefix for a request whose closure has not been solved.
///
/// `bin_paths`, `uninstall` and the shim all need the install root without
/// paying for a network solve, and the closure digest is only knowable after
/// solving. The inventory already records which identity was installed, so the
/// root is recovered from it instead. An ambiguous match is an error rather
/// than a guess: picking the wrong one would run the wrong build.
///
/// Not install-gated: this is exactly the lookup the shim performs, and it
/// reads only the inventory.
fn conda_installed_locator(
    ctx: &Ctx,
    backend_id: &str,
    tv: &ToolVersion,
) -> Result<Option<InstallLocator>> {
    select_installed_identity_with(&ctx.dirs, ctx.platform, backend_id, tv, |root| {
        conda_source_matches(ctx, backend_id, root)
    })?
    .map(|identity| InstallLocator::new(&ctx.dirs, identity))
    .transpose()
}

/// The install identity of the prefix currently satisfying this request.
///
/// Same lookup as [`conda_installed_locator`], but reachable with only `dirs` and
/// a platform. `osdk.lock` is written from a context that has no `Ctx`, and the
/// closure digest it needs to record lives in this identity's materials. Sharing
/// the selection with the locator matters more than the convenience: a lock
/// entry describing a different prefix from the one `bin_paths` resolves would
/// be a lock that does not describe what runs.
///
/// Not install-gated -- it only reads the inventory.
pub fn installed_identity(
    dirs: &Dirs,
    platform: Platform,
    backend_id: &str,
    tv: &ToolVersion,
) -> Result<Option<InstallIdentity>> {
    select_installed_identity(dirs, platform, backend_id, tv)
}

/// Shared body behind [`installed_identity`] and [`conda_installed_locator`], so
/// the two cannot drift into selecting different prefixes.
fn select_installed_identity(
    dirs: &Dirs,
    platform: Platform,
    backend_id: &str,
    tv: &ToolVersion,
) -> Result<Option<InstallIdentity>> {
    select_installed_identity_with(dirs, platform, backend_id, tv, |_| true)
}

fn select_installed_identity_with(
    dirs: &Dirs,
    platform: Platform,
    backend_id: &str,
    tv: &ToolVersion,
    source_matches: impl Fn(&Path) -> bool,
) -> Result<Option<InstallIdentity>> {
    let expected_options = crate::backend::dynamic::identity_options(backend_id, &tv.options)?;
    // Scan only this tool's own subtree: the filter below already requires
    // `identity.tool == backend_id`, so walking every other tool's installs
    // could never contribute a candidate. `reshim` reaches this once per version
    // through `bin_paths`, and again through `bin_names`, so on a machine with
    // large SDKs installed the full walk dominated the whole command.
    let report = crate::inventory::scan_installs_for_tool(
        &dirs.installs,
        backend_id,
        &crate::inventory::ScanOptions::tolerant(),
    )?;
    let mut candidates = report.installs.into_iter().filter(|install| {
        let identity = &install.manifest.identity;
        identity.tool == backend_id
            && identity.version == tv.version
            && identity.platform == platform.to_string()
            && identity.scope == InstallScope::Isolated
            && source_matches(&install.install_root)
            && identity.material_options == expected_options
            && tv
                .options
                .get(crate::pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION)
                .is_none_or(|digest| identity.materials.get("artifact-checksum") == Some(digest))
    });
    let Some(first) = candidates.next() else {
        return Ok(None);
    };
    if candidates.next().is_some() {
        return Err(Error::other(format!(
            "conda install identity for `{backend_id}@{}` is ambiguous across multiple solved closures; uninstall the unwanted prefix or pin the channels that produced the one you want",
            tv.version
        )));
    }
    Ok(Some(first.manifest.identity))
}

fn conda_source_matches(ctx: &Ctx, backend: &str, root: &Path) -> bool {
    let Some(pin) = ctx
        .config
        .tool_sources(backend)
        .and_then(|cfg| cfg.pin.as_deref())
    else {
        return true;
    };
    let Some(backend) = CondaBackend::from_id(backend) else {
        return false;
    };
    let sources = crate::source::select::effective_sources(ctx, &backend);
    let Some(source) = sources.iter().find(|source| source.id == pin) else {
        return false;
    };
    conda_channel_receipt_matches(root, source)
}

fn conda_channel_receipt_matches(root: &Path, source: &Source) -> bool {
    let Ok(bytes) = std::fs::read(root.join(CHANNEL_RECEIPT)) else {
        return false;
    };
    let Ok(channels) = serde_json::from_slice::<Vec<String>>(&bytes) else {
        return false;
    };
    !channels.is_empty()
        && channels
            .iter()
            .all(|channel| crate::source::url_is_under_base(channel, &source.download_url))
}

/// The prefix root for an installed version, or the legacy flat path.
///
/// Falling back keeps `bin_paths` total: it is called on paths that may not be
/// installed yet, and must not fail merely because nothing is on disk.
fn conda_prefix_root(ctx: &Ctx, backend_id: &str, tv: &ToolVersion) -> PathBuf {
    conda_installed_locator(ctx, backend_id, tv)
        .ok()
        .flatten()
        .map(|locator| locator.install_root().to_path_buf())
        .unwrap_or_else(|| ctx.dirs.install_path(backend_id, &tv.version))
}

/// Publish inventory and the artifact receipt, then mark the prefix complete.
///
/// Deliberately not `dynamic::finalize_artifact_install`, which rejects every
/// symlink under the install root. Conda packages legitimately contain them:
/// `zlib` on linux-64 ships `lib/libz.so -> libz.so.1.2.13`, and versioned
/// shared libraries are the norm rather than the exception, so the shared
/// helper would make this backend unusable on Linux. The traversal protection
/// that matters here is applied where the untrusted input actually enters --
/// archive names are validated before extraction -- and every published bin is
/// still required to resolve to a real file inside the prefix.
#[cfg(feature = "install")]
fn finalize_conda_install(locator: &InstallLocator) -> Result<()> {
    let root = locator.install_root();
    let result = (|| -> Result<()> {
        let mut manifest = DynamicToolManifest::from_identity(locator.identity().clone())?;
        let canonical_root = dunce::canonicalize(root).map_err(|error| Error::io(root, error))?;
        // Record the whole prefix but mark who owns what. Dropping the
        // closure's commands here would be irreversible: the manifest is the
        // only inventory the shim layer reads, so a withheld command could
        // never be recovered, and `[shims] include` would silently do nothing.
        let owned = owned_bin_names(root);

        for directory in conda_bin_dirs(root) {
            for name in crate::backend::bin_names_in_dirs(std::slice::from_ref(&directory)) {
                let owned_by_request = owned
                    .as_ref()
                    .map(|owned| owned.contains(&name))
                    // No ownership record at all: treat everything as the
                    // package's own, which exports too much rather than nothing.
                    //
                    // An empty record is not this case -- it reports that the
                    // package owns nothing, so every command here belongs to the
                    // closure and is withheld by default. See docs/bugs/006.
                    .unwrap_or(true);
                let Some(path) = executable_in_dir(&directory, &name) else {
                    continue;
                };
                // Resolve through any symlink and require the target to stay
                // inside the prefix: a package must not export a command that
                // points at the rest of the filesystem.
                let canonical =
                    dunce::canonicalize(&path).map_err(|error| Error::io(&path, error))?;
                let Ok(relative) = canonical.strip_prefix(&canonical_root) else {
                    return Err(Error::other(format!(
                        "conda command `{name}` resolves outside {}",
                        root.display()
                    )));
                };
                manifest.bins.push(DynamicToolBin {
                    name,
                    path: relative.to_string_lossy().replace('\\', "/"),
                    owned: owned_by_request,
                });
            }
        }
        manifest
            .bins
            .sort_by(|left, right| left.name.cmp(&right.name));
        manifest
            .bins
            .dedup_by(|left, right| left.name == right.name);

        let materials = locator.identity().materials.clone();
        crate::pipeline::write_artifact_receipt_at(
            root,
            &crate::pipeline::ArtifactReceipt {
                // A prefix is solved, not fetched from one address; the channel
                // set that produced it is already part of the identity.
                url: String::new(),
                file_name: materials.get("artifact-file").cloned().unwrap_or_default(),
                checksum: materials.get("artifact-checksum").cloned(),
                evidence: Vec::new(),
            },
        )?;
        manifest.write_atomic(root)?;
        crate::store::manifest::Manifest::record_tree(
            root,
            &locator.identity().tool,
            &locator.identity().version,
        )?;
        std::fs::write(root.join(".osdk-complete"), b"")
            .map_err(|error| Error::io(root.join(".osdk-complete"), error))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(root);
    }
    result
}

#[cfg(feature = "install")]
fn executable_in_dir(directory: &Path, name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [format!("{name}.exe")];
    #[cfg(not(windows))]
    let candidates = [name.to_string()];
    candidates
        .into_iter()
        .map(|candidate| directory.join(candidate))
        .find(|candidate| candidate.is_file())
}

/// The MSYS2 environments conda repackages, in conda's own preference order.
///
/// Only the first one present in a prefix is used. Conda warns when a prefix
/// carries more than one, because two of these are two incompatible runtimes
/// and putting both on PATH would decide per command which of them wins.
const MSYS2_ENVIRONMENTS: &[&str] = &["ucrt64", "clang64", "mingw64", "clangarm64"];

/// Directories inside a conda prefix that can hold executables.
///
/// There is no single conda bin directory. On Windows a prefix has up to seven,
/// and which one a package uses is a property of how that package was built,
/// not something the prefix declares. This list and its order are conda's own
/// (`_get_path_dirs` in `conda/activate.py`); the order matters because it is
/// what decides which binary wins when two directories carry the same name.
/// Getting the set wrong fails silently: the package installs correctly and
/// then exports nothing.
///
/// Beyond the three classic locations (prefix root, `Scripts\`, `Library\bin\`):
///
/// * `Library\<msys2 env>\bin` -- the modern MSYS2 environments, see
///   [`MSYS2_ENVIRONMENTS`].
/// * `Library\mingw-w64\bin` -- the legacy MSYS2 variant, used by the `m2w64-*`
///   packages; `conda:m2w64-toolchain` puts its whole GCC cross toolchain there.
/// * `Library\usr\bin` -- where every `m2-*` package lands. Verified on win-64:
///   without it `conda:m2-make`, `conda:m2-bash` and `conda:m2-pkg-config` each
///   install correctly and then publish zero commands.
/// * `bin\` -- packages cross-built from a unix layout (ripgrep installs
///   `bin\rg.exe`). Verified by installing `conda:ripgrep` on win-64.
///
/// Only existing directories are returned, so a prefix that lacks one of these
/// does not contribute a dead PATH entry.
fn conda_bin_dirs(root: &std::path::Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let library = root.join("Library");
        candidates.push(root.to_path_buf());
        if let Some(variant) = MSYS2_ENVIRONMENTS
            .iter()
            .find(|variant| library.join(variant).is_dir())
        {
            candidates.push(library.join(variant).join("bin"));
        }
        candidates.push(library.join("mingw-w64").join("bin"));
        candidates.push(library.join("usr").join("bin"));
        candidates.push(library.join("bin"));
        candidates.push(root.join("Scripts"));
        candidates.push(root.join("bin"));
    } else {
        candidates.push(root.join("bin"));
    }
    candidates.retain(|candidate| candidate.is_dir());
    candidates
}

/// File listing the paths the requested package itself installed.
///
/// Written beside the other osdk metadata so `bin_names` can tell the package's
/// own commands from the ones its dependencies contributed.
const OWNED_PATHS_FILE: &str = ".osdk-conda-paths.json";

/// Ownership of a prefix's commands, as established during install.
///
/// Keeping these two cases apart is the whole point. An empty owned list is a
/// *fact* about a metapackage -- `m2-base` ships three non-executable helper
/// files and nothing else -- not a failure to determine ownership. Conflating
/// them made `conda:m2-base` fall back to publishing its entire prefix: 251
/// commands including `find`, `sort`, `ls` and `link`, each shadowing the
/// Windows command of the same name. See docs/bugs/006.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ownership {
    /// The requested package was matched during extraction; these are the files
    /// it installed. Legitimately empty for a metapackage.
    Known(Vec<String>),
    /// The requested package was never matched, so nothing can be said about
    /// which files belong to it.
    Unknown,
}

/// Read the file list a package records in its own `info/paths.json`.
///
/// Conda records every file a package installs there, which is what makes
/// ownership answerable at all. The record is read from the verified archive
/// being unpacked, not from the shared prefix: every package unpacks into the
/// same prefix and overwrites `info/paths.json`, so a package that omits the
/// file would otherwise inherit the previous package's list and report its
/// dependencies' commands as its own. A package that omits it (or writes
/// something unparseable) yields an empty list; having *seen* the package is
/// what makes ownership known, so that still counts as `Known`.
#[cfg(feature = "install")]
fn read_archive_package_paths(archive: &std::path::Path) -> Vec<String> {
    use rattler_conda_types::package::CondaArchiveType;

    let Some(archive_type) = CondaArchiveType::try_from(archive) else {
        return Vec::new();
    };
    let Ok(file) = std::fs::File::open(archive) else {
        return Vec::new();
    };
    let Ok(content) = rattler_package_streaming::seek::read_package_file_content(
        file,
        archive_type,
        std::path::Path::new("info/paths.json"),
    ) else {
        return Vec::new();
    };
    parse_package_paths(&content)
}

/// Parse the `paths` array of an `info/paths.json` payload.
#[cfg(feature = "install")]
fn parse_package_paths(content: &[u8]) -> Vec<String> {
    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(content) else {
        return Vec::new();
    };
    parsed
        .get("paths")
        .and_then(|paths| paths.as_array())
        .map(|paths| {
            paths
                .iter()
                .filter_map(|entry| entry.get("_path").and_then(|path| path.as_str()))
                .map(|path| path.replace('\\', "/"))
                .collect()
        })
        .unwrap_or_default()
}

/// Persist the ownership record into the prefix.
///
/// `Unknown` deliberately writes no file: absence is how a reader tells it from
/// `Known(vec![])`, which writes an empty array.
#[cfg(feature = "install")]
fn write_owned_paths(prefix: &std::path::Path, owned: &Ownership) -> Result<()> {
    let target = prefix.join(OWNED_PATHS_FILE);
    match owned {
        Ownership::Known(paths) => {
            let text = serde_json::to_string(paths)?;
            std::fs::write(&target, text).map_err(|error| Error::io(&target, error))
        }
        // Clear any record an earlier install of this prefix left behind, so a
        // stale file cannot be mistaken for this install's answer.
        Ownership::Unknown => match std::fs::remove_file(&target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(Error::io(&target, error)),
        },
    }
}

/// Load the owned-path list, if this prefix recorded one.
fn owned_paths(prefix: &std::path::Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(prefix.join(OWNED_PATHS_FILE)).ok()?;
    serde_json::from_str::<Vec<String>>(&text).ok()
}

/// Commands the requested package itself installs, as bare names.
///
/// Returns `None` only when ownership was never established (no record on
/// disk), which the caller treats as "expose everything".
///
/// An empty record returns `Some(vec![])`, not `None`: a metapackage that ships
/// no commands of its own is a determinate answer, and answering it with the
/// whole prefix is how `conda:m2-base` came to publish 251 msys commands over
/// the Windows ones. See docs/bugs/006.
fn owned_bin_names(prefix: &std::path::Path) -> Option<Vec<String>> {
    let owned = owned_paths(prefix)?;
    Some(bin_names_from_paths(prefix, &owned))
}

/// A command the ownership-empty warning can name as an example.
///
/// The manifest lists the whole prefix, so the first withheld name is usually
/// an unrelated dependency's tool -- for `conda:mysql` that is `c_rehash`, an
/// OpenSSL helper. Prefer a name that shares the requested package's prefix;
/// when none does, the caller keeps a placeholder rather than recommending
/// something unrelated.
fn withheld_example(prefix: &std::path::Path, package: &str) -> Option<String> {
    let manifest = crate::inventory::DynamicToolManifest::load(prefix).ok()?;
    manifest
        .bins
        .iter()
        .filter(|bin| !bin.owned)
        .map(|bin| bin.name.as_str())
        .find(|name| name.starts_with(package))
        .map(str::to_string)
}

/// The scope prefix a recovery hint must carry: `-g` only when the version was
/// selected in the user config.
///
/// A project-level `config set` cannot recover a global install once the shell
/// leaves that project, so the hint has to name the layer that selected the
/// tool. `where -g` is npm-only and cannot answer this for conda; the merged
/// entry's provenance can. See docs/bugs/008.
fn recovery_scope_prefix(config: &crate::config::Config, tool: &str) -> &'static str {
    if matches!(
        config.tool_origin(tool),
        Some(crate::config::ToolConfigOrigin::GlobalConfig(_))
    ) {
        "-g "
    } else {
        ""
    }
}

/// The recovery command an empty-ownership warning names, scoped to the layer
/// that selected the tool.
fn expose_command_hint(config: &crate::config::Config, tool: &str, example: &str) -> String {
    format!(
        "osdk config set {}shims.{tool}.expose \"{example}\"",
        recovery_scope_prefix(config, tool)
    )
}

/// Which of a package's recorded paths are commands, judged by path alone.
///
/// This is the persisted-record view used by [`owned_bin_names`]: it answers
/// from `.osdk-conda-paths.json` without stat-ing the prefix, because the
/// record is the package's own manifest of what it installed.
///
/// The install-time *trigger* uses [`existing_command_names`] instead. A path
/// merely sitting in a bin directory is not a command if the file there is not
/// executable (`mysql` ships `bin/README`, mode 0644), and deciding the trigger
/// by path alone would wrongly conclude the package has commands and suppress
/// its components. See docs/bugs/006.
fn bin_names_from_paths(prefix: &std::path::Path, owned: &[String]) -> Vec<String> {
    let bin_dirs = relative_bin_dirs(prefix);

    let mut names: Vec<String> = owned
        .iter()
        .filter_map(|path| {
            // A path directly inside one of the bin directories is a command;
            // anything nested deeper is a resource that merely lives there.
            //
            // A path with no separator sits in the prefix root, which is itself
            // a command directory on Windows. Everything else must match a bin
            // directory exactly -- matching a prefix would wrongly accept
            // `lib/libclang.so` as a command just because the root qualifies.
            let (directory, file) = match path.rsplit_once('/') {
                Some((directory, file)) => (directory, file),
                None => ("", path.as_str()),
            };
            if !bin_dirs.iter().any(|bin| bin == directory) {
                return None;
            }
            // Sitting in a bin directory is not enough to be a command. A conda
            // bin directory is a plain directory, so packages ship their
            // libraries next to the executables that load them: conda-forge'
            // `zstd` records `Library/bin/zstd.dll` and `Library/bin/libzstd.dll`
            // beside `Library/bin/zstd.exe`, and the MSYS2 packages put
            // `msys-2.0.dll` next to every tool in `Library/usr/bin`.
            //
            // `exe_stem` cannot reject these: it only strips a known executable
            // suffix and returns the name unchanged otherwise, so `zstd.dll`
            // survives as the command name `zstd.dll` and the shim layer
            // generates a shim for a library. The directory scan in
            // `bin_names_in_dirs` already filters by extension, so this path
            // has to apply the same rule or the two disagree about what a
            // command is -- and this is the path `bin_names` returns from when
            // ownership is known, which is exactly when shims are generated.
            //
            // Unix is deliberately left alone: the mode bit is the real test
            // there, extensionless commands are the norm, and this record
            // describes files that may not be present to stat.
            #[cfg(windows)]
            if !crate::backend::has_executable_extension(std::path::Path::new(file)) {
                return None;
            }
            crate::backend::exe_stem(std::path::Path::new(file))
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The prefix-relative command directories, using the same list PATH is built
/// from rather than a second opinion.
fn relative_bin_dirs(prefix: &std::path::Path) -> Vec<String> {
    conda_bin_dirs(prefix)
        .iter()
        .filter_map(|dir| dir.strip_prefix(prefix).ok())
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// Commands among `owned` that are executable files in the prefix right now.
///
/// The install-time trigger must use the same test as the directory scan in
/// [`finalize_conda_install`](crate::backend::bin_names_in_dirs): a path that
/// merely sits in a bin directory is not a command if the file is not
/// executable there. A metapackage can ship a non-executable file in `bin`
/// (`mysql`'s `bin/README`, mode 0644) and no command at all; judging by path
/// alone would suppress its components' commands. See docs/bugs/006.
fn existing_command_names(prefix: &Path, owned: &[String]) -> Vec<String> {
    let bin_dirs = relative_bin_dirs(prefix);
    let mut names: Vec<String> = owned
        .iter()
        .filter_map(|path| {
            let (directory, file) = match path.rsplit_once('/') {
                Some((directory, file)) => (directory, file),
                None => ("", path.as_str()),
            };
            if !bin_dirs.iter().any(|bin| bin == directory) {
                return None;
            }
            let full = prefix.join(path);
            if !crate::backend::is_published_command_file(&full) {
                return None;
            }
            crate::backend::exe_stem(Path::new(file))
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Decide what an install publishes, given the requested package's own files
/// and the files of its same-family direct dependencies.
///
/// A metapackage such as `mysql` owns files but no commands: it pins
/// `mysql-server` and `mysql-client`, which do carry `mysqld`, `mysql` and
/// `mysqladmin`. When -- and only when -- the requested package itself has no
/// commands, those components' commands become the published set. A package
/// that has commands of its own (`postgresql`, `ruff`) is not widened.
///
/// The same-family component set is computed from the solved main package's
/// direct `depends` in [`family_package_names`]; this function only merges the
/// paths already captured for those components, so a transitive dependency that
/// happens to share the prefix can never slip in. See docs/bugs/006.
///
/// "Has commands of its own" is judged against the files actually extracted,
/// not the shape of the path list: a `bin/README` that is not executable is not
/// a command, and a metapackage that ships one must still publish its
/// components. See [`existing_command_names`].
fn merge_family_commands(
    prefix: &Path,
    main_paths: Vec<String>,
    family_paths: Vec<String>,
) -> Ownership {
    if !existing_command_names(prefix, &main_paths).is_empty() {
        return Ownership::Known(main_paths);
    }
    let mut merged = main_paths;
    merged.extend(family_paths);
    // The persisted record must not depend on extraction order.
    merged.sort();
    merged.dedup();
    Ownership::Known(merged)
}

/// The requested package's direct dependencies that are its own components.
///
/// A component is a direct dependency whose normalized name starts with
/// `<package>-`: `mysql` -> `mysql-server`, `mysql-client`. Only the solved main
/// package's `depends` are read -- not the rest of the closure, not the `with`
/// option, and not the files that happened to land in the prefix. `m2-base`
/// depends on `m2-coreutils`, which does not match `m2-base-`, so it stays
/// withheld. See docs/bugs/006.
#[cfg(feature = "install")]
fn family_package_names(package: &str, depends: &[String]) -> std::collections::BTreeSet<String> {
    let prefix = format!("{package}-");
    depends
        .iter()
        .filter_map(|spec| rattler_conda_types::PackageName::from_matchspec_str(spec).ok())
        .map(|name| name.as_normalized().to_string())
        .filter(|name| name.starts_with(&prefix))
        .collect()
}

/// The archive file name for a package URL.
///
/// Taken from the URL's own path rather than from a server-supplied metadata
/// field, and rejected outright if it could escape the scratch directory it is
/// joined onto. A channel is a remote party; a record claiming to be called
/// `../../evil` must not be able to write outside the download dir.
#[cfg(feature = "install")]
fn archive_file_name(url: &url::Url) -> Option<String> {
    let name = url.path_segments()?.next_back()?;
    let decoded = percent_decode(name);
    let candidate = decoded.as_str();
    if candidate.is_empty()
        || candidate == "."
        || candidate == ".."
        || candidate.contains(['/', '\\', ':'])
        || candidate.contains('\0')
    {
        return None;
    }
    Some(decoded)
}

/// Decode `%xx` escapes so a percent-encoded separator cannot slip past the
/// checks above after the filesystem sees it.
#[cfg(feature = "install")]
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a channel base is known to publish CEP-16 sharded repodata.
///
/// Sharded indexes let a query fetch only the packages it asked about
/// (`repodata_shards.msgpack.zst` is 0.41 MB) instead of a whole subdir's
/// `repodata.json` (268 MB for win-64). At the time of writing only
/// anaconda.org serves them; the Chinese mirrors return 404 for the shard
/// index and rattler falls back to full repodata.
///
/// This is a positive list rather than a live probe: getting it wrong only
/// costs the fallback that would have happened anyway, whereas probing every
/// base on every invocation would cost a round trip each time.
fn serves_sharded_repodata(base: &str) -> bool {
    let base = base.trim_end_matches('/');
    base == UPSTREAM_BASE || base.ends_with("//conda.anaconda.org")
}

/// Whether a conda version denotes a final release.
///
/// Decided structurally rather than by substring matching. In conda's version
/// grammar an alphabetic component (`Iden`) is what marks a prerelease, so
/// `1.0.1rc1` and `2.0alpha` are correctly excluded while `2024.06.1` and the
/// `b` in a hypothetical numeric-only version are not misread. A plain
/// `contains("rc")` test would wrongly flag names like `1.0.0-src`.
#[cfg(feature = "install")]
fn is_stable_version(version: &rattler_conda_types::Version) -> bool {
    if version.is_dev() {
        return false;
    }
    // The local segment (after `+`) is build metadata, not a prerelease
    // marker, so only the version proper is inspected.
    !version
        .segments()
        .flat_map(|segment| segment.components())
        .any(|component| component.as_iden().is_some())
}

/// A conda package installed as its own prefix.
#[derive(Debug)]
pub struct CondaBackend {
    id: String,
    package: String,
}

#[cfg(feature = "install")]
struct ChannelRoutes {
    metadata: Vec<(Option<String>, Vec<String>)>,
    artifact_mirrors: Vec<Source>,
}

impl CondaBackend {
    pub fn from_id(id: &str) -> Option<Self> {
        let id = crate::tool::canonical_dynamic_id(id).ok()?;
        let package = id.strip_prefix("conda:")?.to_string();
        Some(Self { id, package })
    }

    pub fn package(&self) -> &str {
        &self.package
    }

    /// The channels this request solves against, honouring the `channels`
    /// option and falling back to the default channel.
    pub fn channels(&self, options: &BTreeMap<String, String>) -> Result<Vec<ChannelRef>> {
        match options.get("channels") {
            Some(value) => parse_channels(value),
            None => Ok(vec![ChannelRef::parse(DEFAULT_CHANNEL)?]),
        }
    }
    /// Extra packages to solve into this tool's prefix, from the `with` option.
    ///
    /// The value arrives already canonicalized by `canonical_conda_with`
    /// (lower-cased, de-duplicated, sorted, and free of version constraints), so
    /// this only has to split it. Absent option means no extra packages, which
    /// is the ordinary single-package case.
    #[cfg(feature = "install")]
    fn with_packages(&self, options: &BTreeMap<String, String>) -> Result<Vec<String>> {
        let Some(value) = options.get("with") else {
            return Ok(Vec::new());
        };
        Ok(value
            .split(',')
            .filter(|package| !package.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// Order the base URLs used to fetch repodata.
    ///
    /// A pin (or any non-`Auto` selection) is a deliberate user choice and is
    /// always honoured, even when it costs the sharded index. Otherwise the
    /// first source known to serve shards moves to the front, because that
    /// difference is worth far more than the latency the probe measured. The
    /// remaining sources stay available when that preferred metadata path does
    /// not contain the requested package or cannot complete a solve.
    #[cfg(feature = "install")]
    fn metadata_bases(&self, ctx: &Ctx, sources: &[Source]) -> Vec<String> {
        // The pin is recorded against this backend's full id (`conda:clang`),
        // not the bare namespace, so it has to be looked up by `self.id()`.
        let user_chose = !matches!(ctx.config.sources.selection, crate::source::Selection::Auto)
            || ctx
                .config
                .tool_sources(self.id())
                .is_some_and(|tool| tool.pin.is_some());
        Self::ordered_metadata_bases(sources, user_chose)
    }

    #[cfg(feature = "install")]
    fn ordered_metadata_bases(sources: &[Source], user_chose: bool) -> Vec<String> {
        let mut bases = sources
            .iter()
            .map(|source| source.download_url.trim_end_matches('/').to_string())
            .collect::<Vec<_>>();
        if !user_chose {
            if let Some(index) = bases.iter().position(|base| serves_sharded_repodata(base)) {
                let sharded = bases.remove(index);
                bases.insert(0, sharded);
            }
        }
        if bases.is_empty() {
            bases.push(UPSTREAM_BASE.to_string());
        }
        let mut seen = std::collections::BTreeSet::new();
        bases.retain(|base| seen.insert(base.clone()));
        bases
    }

    #[cfg(feature = "install")]
    fn source_policy(
        &self,
        ctx: &Ctx,
        candidates: Vec<Source>,
    ) -> Result<(Vec<Source>, Option<NativeChannels>)> {
        let native = NativeChannels::load();
        if native.as_ref().is_ok_and(Option::is_none) {
            return Ok((candidates, None));
        }
        if let Some(pin) = ctx
            .config
            .tool_sources(self.id())
            .and_then(|cfg| cfg.pin.as_deref())
        {
            if let Some(source) = candidates.iter().find(|source| source.id == pin) {
                return Ok((vec![source.clone()], None));
            }
        }
        Ok((candidates, native?))
    }

    #[cfg(feature = "install")]
    async fn channel_routes(
        &self,
        ctx: &Ctx,
        options: &BTreeMap<String, String>,
    ) -> Result<ChannelRoutes> {
        let candidates = crate::source::select::effective_sources(ctx, self);
        let (candidates, native) = self.source_policy(ctx, candidates)?;
        if let Some(native) = native {
            let explicit = options
                .get("channels")
                .map(|channels| parse_channels(channels))
                .transpose()?;
            let urls = native.urls(explicit.as_deref())?;
            return Ok(ChannelRoutes {
                metadata: vec![(None, urls.into_iter().map(String::from).collect())],
                artifact_mirrors: Vec::new(),
            });
        }

        let sources =
            crate::source::select::ranked_source_candidates(ctx, self, candidates).await?;
        let names = self
            .channels(options)?
            .into_iter()
            .map(|channel| channel.name)
            .collect::<Vec<_>>();
        let metadata = self
            .metadata_bases(ctx, &sources)
            .into_iter()
            .map(|base| (Some(base), names.clone()))
            .collect();
        Ok(ChannelRoutes {
            metadata,
            artifact_mirrors: sources,
        })
    }

    #[cfg(feature = "install")]
    fn gateway(ctx: &Ctx) -> rattler_repodata_gateway::Gateway {
        rattler_repodata_gateway::Gateway::builder()
            .with_cache_dir(ctx.dirs.cache.join("conda").join("repodata"))
            .with_client(ctx.client.clone())
            .with_channel_config(rattler_repodata_gateway::ChannelConfig::default())
            .finish()
    }

    #[cfg(feature = "install")]
    fn artifact_urls(sources: &[Source], original: &url::Url) -> Vec<String> {
        let original = original.as_str();
        let relative = sources
            .iter()
            .map(|source| source.download_url.trim_end_matches('/'))
            .chain(std::iter::once(UPSTREAM_BASE.trim_end_matches('/')))
            .find_map(|base| original.strip_prefix(base))
            .map(|path| path.trim_start_matches('/'));
        let mut urls = relative
            .map(|path| {
                sources
                    .iter()
                    .map(|source| crate::http::join_url(&source.download_url, path))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !urls.iter().any(|url| url == original) {
            urls.push(original.to_string());
        }
        urls
    }

    /// Download and unpack every solved package into one prefix.
    ///
    /// Conda's own model is that a prefix is the union of its packages, so all
    /// of them extract into the same directory rather than into per-package
    /// subdirectories.
    ///
    /// Downloads go through osdk's pipeline rather than rattler's HTTP stack:
    /// it already does resumable transfers, retries and progress reporting, and
    /// reusing it keeps conda downloads behaving like every other backend's.
    /// Each archive is verified against the sha256 from `repodata.json` before
    /// it is unpacked -- note that anaconda.org's *file metadata* API reports an
    /// empty sha256, so repodata is the only usable source for these digests.
    #[cfg(feature = "install")]
    async fn materialize(
        &self,
        ctx: &Ctx,
        sources: &[Source],
        records: &[rattler_conda_types::RepoDataRecord],
        prefix: &std::path::Path,
    ) -> Result<()> {
        let scratch = prefix.join(".osdk-download");
        std::fs::create_dir_all(&scratch).map_err(|error| Error::io(&scratch, error))?;
        // Which direct dependencies are components of the requested package.
        // Computed from the solved main record before extraction so the answer
        // does not depend on the order the closure happens to unpack in.
        let family = records
            .iter()
            .find(|record| record.package_record.name.as_normalized() == self.package)
            .map(|record| family_package_names(&self.package, &record.package_record.depends))
            .unwrap_or_default();
        // Ownership of the requested package's own files, captured mid-loop.
        // Starts Unknown: if the loop never matches the requested package,
        // ownership genuinely was not established and must not be reported as
        // `this package owns nothing''.
        let mut main_paths: Option<Vec<String>> = None;
        let mut family_paths: Vec<String> = Vec::new();

        for record in records {
            let file_name = archive_file_name(&record.url).ok_or_else(|| {
                Error::other(format!(
                    "conda record has no usable file name: {}",
                    record.url
                ))
            })?;
            let file_name = file_name.as_str();
            let archive = scratch.join(file_name);
            let digest = record.package_record.sha256.ok_or_else(|| {
                // Refuse rather than install unverified bytes: every
                // conda-forge record carries a sha256, so a missing one means
                // something is wrong with the channel, not with this code.
                Error::other(format!(
                    "conda package `{file_name}` has no sha256 in repodata; refusing to \
                     install unverified bytes"
                ))
            })?;
            let urls = Self::artifact_urls(sources, &record.url);
            download_verified_conda_artifact(ctx, &urls, &archive, file_name, &hex::encode(digest))
                .await?;

            // Which capture, if any, this package contributes. Every package
            // unpacks into the same prefix, so each one's `info/paths.json`
            // overwrites the last; the record is therefore read from this
            // package's own verified archive, not from the shared prefix.
            //
            // Seeing the package is what makes ownership known, even when it
            // installs nothing itself -- that is exactly the metapackage case.
            // A component that owns no commands contributes nothing, which is
            // the honest answer.
            let name = record.package_record.name.as_normalized();
            let is_main = name == self.package;
            let is_component = family.contains(name);

            let target = prefix.to_path_buf();
            let archive_for_task = archive.clone();
            // Extraction is CPU-bound and synchronous; keep it off the runtime.
            // The paths record is read from the same archive in the same step,
            // so a package that omits it cannot inherit the previous package's
            // list and publish a dependency's commands as its own.
            let captured = tokio::task::spawn_blocking(move || {
                let paths = (is_main || is_component)
                    .then(|| read_archive_package_paths(&archive_for_task));
                rattler_package_streaming::fs::extract(&archive_for_task, &target).map(|_| paths)
            })
            .await
            .map_err(|error| Error::other(format!("conda extraction task failed: {error}")))?
            .map_err(|error| {
                Error::other(format!(
                    "could not extract conda package `{file_name}`: {error}"
                ))
            })?;

            if is_main {
                main_paths = captured;
            } else if is_component {
                if let Some(paths) = captured {
                    family_paths.extend(paths);
                }
            }

            // The archives are large (a single win-64 clang is 132 MB) and the
            // CAS does not own them, so they go as soon as they are unpacked.
            let _ = std::fs::remove_file(&archive);
        }

        std::fs::remove_dir_all(&scratch).map_err(|error| Error::io(&scratch, error))?;
        // A requested package that ships no commands of its own (mysql owns 41
        // non-bin files) publishes the commands its same-family components
        // own. A package that already has commands is left exactly as it was.
        let owned = match main_paths {
            Some(paths) => merge_family_commands(prefix, paths, family_paths),
            None => Ownership::Unknown,
        };
        write_owned_paths(prefix, &owned)?;
        Ok(())
    }

    /// Solve the dependency closure for one exact version.
    ///
    /// This is the step that makes conda different from every other backend
    /// here. `conda:clang` at 23.1.1 is a 0.03 MB metapackage on linux-64; the
    /// compiler is in its dependencies, expressed as constraints like
    /// `clang-23 ==23.1.1 default_h7037f76_0` and `libstdcxx >=15`. Nothing
    /// short of a real solve produces a working install.
    ///
    /// Virtual packages describe the host (glibc version, macOS SDK, CUDA
    /// driver). Without them the solver cannot evaluate constraints such as
    /// `__glibc >=2.17` and rejects packages that would in fact run here.
    #[cfg(feature = "install")]
    async fn solve(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
        routes: &ChannelRoutes,
    ) -> Result<Vec<rattler_conda_types::RepoDataRecord>> {
        use rattler_conda_types::{MatchSpec, ParseStrictness};
        use rattler_solve::{resolvo::Solver, SolverImpl as _, SolverTask};

        let platforms = Self::query_platforms(ctx)?;

        // Pin the exact version the user asked for, and let the solver choose
        // the build. `==` would also demand an exact build string.
        let spec_text = format!("{}={}", self.package, tv.version);
        let spec = MatchSpec::from_str(&spec_text, ParseStrictness::Lenient)
            .map_err(|error| Error::config(format!("invalid conda spec `{spec_text}`: {error}")))?;

        // `with` packages join the *same* solve rather than getting a prefix of
        // their own. That is the whole point of the option: one solve is what
        // guarantees the versions are mutually compatible and that a shared
        // transitive dependency -- on Windows, crucially, `msys2-conda-epoch`
        // and its single `msys-2.0.dll` -- is materialized exactly once.
        // Installing them as separate tools cannot offer either property.
        //
        // They carry no version constraint by design; the solver picks whatever
        // is compatible with the main package's pinned version.
        let mut specs = vec![spec];
        for package in self.with_packages(&tv.options)? {
            let spec =
                MatchSpec::from_str(&package, ParseStrictness::Lenient).map_err(|error| {
                    Error::config(format!("invalid conda spec `{package}`: {error}"))
                })?;
            specs.push(spec);
        }

        let virtual_packages = rattler_virtual_packages::VirtualPackage::detect(
            &rattler_virtual_packages::VirtualPackageOverrides::default(),
            Some(&ctx.dirs.cache.join("conda").join("virtual-packages")),
        )
        .map_err(|error| Error::other(format!("could not detect virtual packages: {error}")))?
        .into_iter()
        .map(rattler_conda_types::GenericVirtualPackage::from)
        .collect::<Vec<_>>();

        let gateway = Self::gateway(ctx);
        let mut last_error = None;
        for (index, (base, channels)) in routes.metadata.iter().enumerate() {
            let result = async {
                let channels = self.resolved_channels(ctx, base.as_deref(), channels)?;
                // Recursive: the whole closure is needed, not just the root
                // match. Every spec has to be queried, not only the main one.
                let available = gateway
                    .query(channels, platforms.clone(), specs.clone())
                    .recursive(true)
                    .await
                    .map_err(|error| {
                        Error::other(format!("conda repodata query failed: {error}"))
                    })?;
                let task = SolverTask {
                    virtual_packages: virtual_packages.clone(),
                    specs: specs.clone(),
                    // Strict priority is what makes `channels = ["nvidia", ...]`
                    // meaningful inside one source root.
                    channel_priority: rattler_solve::ChannelPriority::Strict,
                    ..SolverTask::from_iter(&available)
                };
                Solver
                    .solve(task)
                    .map(|solved| solved.records)
                    .map_err(|error| {
                        Error::other(format!("conda dependency solve failed: {error}"))
                    })
            }
            .await;
            match result {
                Ok(records) => return Ok(records),
                Err(error) => {
                    tracing::warn!(
                        source = %base.as_deref().unwrap_or("condarc"),
                        attempt = index + 1,
                        total = routes.metadata.len(),
                        error = %error,
                        "conda metadata source failed; trying the next source"
                    );
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
            tool: self.id.clone(),
            tried: routes.metadata.len(),
        }))
    }

    /// Resolve the configured channels against a channel config.
    #[cfg(feature = "install")]
    fn resolved_channels(
        &self,
        ctx: &Ctx,
        base: Option<&str>,
        channels: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Vec<rattler_conda_types::Channel>> {
        use rattler_conda_types::{Channel, ChannelConfig};

        let base = base.unwrap_or(UPSTREAM_BASE);
        let channel_alias = url::Url::parse(&format!("{base}/")).map_err(|error| {
            Error::config(format!("invalid conda channel base `{base}`: {error}"))
        })?;
        let config = ChannelConfig {
            channel_alias,
            root_dir: ctx.dirs.cache.join("conda"),
        };
        channels
            .into_iter()
            .map(|channel| {
                let channel = channel.as_ref();
                Channel::from_str(channel, &config).map_err(|error| {
                    Error::config(format!("invalid conda channel `{channel}`: {error}"))
                })
            })
            .collect()
    }

    /// The subdirs a solve must consider: the platform's own, plus `noarch`.
    ///
    /// `noarch` is not optional. Pure-Python and data-only packages live there
    /// exclusively, so leaving it out makes ordinary dependency closures
    /// unsolvable rather than merely incomplete.
    #[cfg(feature = "install")]
    fn query_platforms(ctx: &Ctx) -> Result<Vec<rattler_conda_types::Platform>> {
        use std::str::FromStr as _;

        let subdir = subdir_for(ctx.platform).ok_or_else(|| {
            Error::other(format!(
                "conda packages are not published for {}",
                ctx.platform
            ))
        })?;
        let native = rattler_conda_types::Platform::from_str(subdir).map_err(|error| {
            Error::other(format!("unsupported conda subdir `{subdir}`: {error}"))
        })?;
        Ok(vec![native, rattler_conda_types::Platform::NoArch])
    }

    #[cfg(feature = "install")]
    async fn versions_from_channels(
        &self,
        ctx: &Ctx,
        options: &BTreeMap<String, String>,
    ) -> Result<Vec<VersionInfo>> {
        use rattler_conda_types::{MatchSpec, PackageName, ParseStrictness};
        use std::str::FromStr as _;

        let platforms = Self::query_platforms(ctx)?;
        let name = PackageName::from_str(&self.package)
            .map_err(|error| Error::config(format!("invalid conda package name: {error}")))?;
        let spec = MatchSpec::from_str(name.as_normalized(), ParseStrictness::Lenient)
            .map_err(|error| Error::config(format!("invalid conda match spec: {error}")))?;
        let routes = self.channel_routes(ctx, options).await?;
        let gateway = Self::gateway(ctx);
        let mut last_error = None;
        for (index, (base, channels)) in routes.metadata.iter().enumerate() {
            // Listing asks only for records for the root package.
            let result = async {
                let channels = self.resolved_channels(ctx, base.as_deref(), channels)?;
                gateway
                    .query(channels, platforms.clone(), [spec.clone()])
                    .recursive(false)
                    .await
                    .map_err(|error| Error::other(format!("conda repodata query failed: {error}")))
            }
            .await;
            let label = base.as_deref().unwrap_or("condarc");
            match result {
                Ok(records) => {
                    let mut versions = std::collections::BTreeSet::new();
                    for repo in records.iter() {
                        for record in repo.iter() {
                            versions.insert(record.package_record.version.version().clone());
                        }
                    }
                    if versions.is_empty() {
                        last_error = Some(Error::other(format!(
                            "no conda package `{}` found at {label}",
                            self.package
                        )));
                        continue;
                    }
                    return Ok(versions
                        .into_iter()
                        .map(|version| VersionInfo {
                            stable: is_stable_version(&version),
                            version: version.to_string(),
                            lts: None,
                        })
                        .collect());
                }
                Err(error) => {
                    tracing::warn!(
                        source = %label, attempt = index + 1, total = routes.metadata.len(), error = %error,
                        "conda metadata source failed"
                    );
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
            tool: self.id.clone(),
            tried: routes.metadata.len(),
        }))
    }
}

#[cfg(feature = "install")]
async fn download_verified_conda_artifact(
    ctx: &Ctx,
    urls: &[String],
    archive: &Path,
    file_name: &str,
    expected_sha256: &str,
) -> Result<()> {
    let mut last_error = None;
    for (index, url) in urls.iter().enumerate() {
        let _ = std::fs::remove_file(archive);
        let result = async {
            crate::pipeline::download::download(
                &ctx.client,
                url,
                archive,
                file_name,
                ctx.show_progress,
            )
            .await?;
            crate::pipeline::verify::verify_file(
                archive,
                expected_sha256,
                crate::pipeline::HashAlgo::Sha256,
                file_name,
            )
        }
        .await;
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                tracing::warn!(
                    url = %url,
                    attempt = index + 1,
                    total = urls.len(),
                    "{}",
                    crate::i18n::trf(
                        "log.download_failover",
                        &[("err", &error.to_string())]
                    )
                );
                let _ = std::fs::remove_file(archive);
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| Error::NoUsableSource {
        tool: "conda".into(),
        tried: urls.len(),
    }))
}

#[async_trait]
impl Backend for CondaBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn default_sources(&self) -> Vec<Source> {
        let mut sources = vec![Source::official("anaconda", UPSTREAM_BASE)];
        for (id, base, priority) in MIRRORS {
            sources.push(Source::mirror(id, base, *priority));
        }
        sources
    }

    fn probe_url(&self, ctx: &Ctx, source: &Source) -> Option<String> {
        if source.kind == crate::source::SourceKind::Mirror && source.id.starts_with("condarc-") {
            return source.index_url.clone();
        }
        // `noarch/repodata.json.zst` exists on every mirror that carries the
        // channel at all, so a probe that fetches it measures the path an
        // install actually uses rather than the host's front page.
        let _ = ctx;
        Some(format!(
            "{}/{DEFAULT_CHANNEL}/noarch/repodata.json.zst",
            source.download_url.trim_end_matches('/')
        ))
    }

    #[cfg(feature = "install")]
    fn restrict_sources(&self, ctx: &Ctx, sources: Vec<Source>) -> Result<Vec<Source>> {
        let (sources, native) = self.source_policy(ctx, sources)?;
        if let Some(native) = native {
            return Ok(native
                .urls(None)?
                .into_iter()
                .enumerate()
                .map(|(index, url)| {
                    let probe = crate::http::join_url(url.as_str(), "noarch/repodata.json");
                    Source::mirror(&format!("condarc-{}", index + 1), url.as_str(), 0)
                        .with_index(&probe)
                })
                .collect());
        }
        Ok(sources)
    }

    #[cfg(feature = "install")]
    async fn list_remote_versions(&self, ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        self.versions_from_channels(ctx, &BTreeMap::new()).await
    }

    #[cfg(feature = "install")]
    async fn resolve_version(
        &self,
        ctx: &Ctx,
        req: &crate::version::ToolRequest,
    ) -> Result<ToolVersion> {
        use crate::version::{select_version, VersionSpec};
        let version = match &req.spec {
            VersionSpec::Exact(version) => version.clone(),
            spec => {
                let versions = self.versions_from_channels(ctx, &req.options).await?;
                select_version(spec, &versions)
                    .map(|chosen| chosen.version.clone())
                    .ok_or_else(|| Error::VersionResolve {
                        tool: self.id.clone(),
                        spec: spec.to_string(),
                        hint: Some(crate::version::no_match_hint(
                            spec,
                            &versions,
                            crate::config::PrereleasePolicy::Allow,
                        )),
                    })?
            }
        };
        let mut resolved = ToolVersion::new(self.id(), version);
        resolved.options = req.options.clone();
        Ok(resolved)
    }

    #[cfg(feature = "install")]
    async fn install_inner(&self, ctx: &InstallCtx<'_>, tv: &ToolVersion) -> Result<()> {
        let ctx = ctx.ctx;
        let routes = self.channel_routes(ctx, &tv.options).await?;
        let records = self.solve(ctx, tv, &routes).await?;

        // The install root is fingerprinted by the solved closure, so two
        // different builds of the same version coexist instead of clobbering
        // each other. It is knowable only after solving.
        let locator = conda_install_locator(ctx, self.id(), tv, &records)?;
        let _lock = crate::backend::dynamic::acquire_install_lock(&locator, "conda").await?;
        let root = locator.install_root().to_path_buf();

        // Build into a scratch prefix and move it into place only once every
        // package is unpacked, so an interrupted install never leaves a
        // half-populated prefix that later looks complete.
        let staging = locator.scratch_root().to_path_buf();
        if staging.exists() {
            std::fs::remove_dir_all(&staging).map_err(|error| Error::io(&staging, error))?;
        }
        if let Some(parent) = staging.parent() {
            std::fs::create_dir_all(parent).map_err(|error| Error::io(parent, error))?;
        }
        std::fs::create_dir_all(&staging).map_err(|error| Error::io(&staging, error))?;

        let result = async {
            self.materialize(ctx, &routes.artifact_mirrors, &records, &staging)
                .await?;
            let channels = records
                .iter()
                .map(|record| record.channel.clone())
                .collect::<std::collections::BTreeSet<_>>();
            std::fs::write(
                staging.join(CHANNEL_RECEIPT),
                serde_json::to_vec(&channels)?,
            )
            .map_err(|error| Error::io(staging.join(CHANNEL_RECEIPT), error))?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
            return result;
        }

        if root.exists() {
            std::fs::remove_dir_all(&root).map_err(|error| Error::io(&root, error))?;
        }
        if let Some(parent) = root.parent() {
            std::fs::create_dir_all(parent).map_err(|error| Error::io(parent, error))?;
        }
        std::fs::rename(&staging, &root).map_err(|error| Error::io(&root, error))?;

        // Only now is the version usable. The inventory manifest and artifact
        // receipt are what let `osdk exec` resolve this prefix at all; the
        // completion marker alone is not enough for a dynamic namespace.
        finalize_conda_install(&locator)
    }

    #[cfg(feature = "install")]
    fn install_matches_source(
        &self,
        _ctx: &Ctx,
        _tv: &ToolVersion,
        root: &Path,
        _identity: &InstallIdentity,
        source: &Source,
    ) -> Result<bool> {
        Ok(conda_channel_receipt_matches(root, source))
    }

    #[cfg(feature = "install")]
    async fn uninstall(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<()> {
        let Some(locator) = conda_installed_locator(ctx, self.id(), tv)? else {
            return Ok(());
        };
        let _lock = crate::backend::dynamic::acquire_install_lock(&locator, "conda").await?;
        let root = locator.install_root();
        match std::fs::symlink_metadata(root) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                std::fs::remove_dir_all(root).map_err(|error| Error::io(root, error))?;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::io(root, error)),
        }
        Ok(())
    }

    fn list_installed(&self, ctx: &Ctx) -> Result<Vec<String>> {
        // Scan only this backend's own subtree. Scanning from the installs
        // root walked every unrelated tool as well, and `reshim` calls this
        // once per backend per version, so a machine with large SDKs installed
        // paid tens of thousands of directory reads per call for installs it
        // then filtered out anyway.
        // Tolerant: listing what is installed must not fail wholesale because
        // one install is damaged, or the user cannot even see the rest to
        // uninstall the broken one.
        let report = crate::inventory::scan_installs_for_tool(
            &ctx.dirs.installs,
            self.id(),
            &crate::inventory::ScanOptions::tolerant(),
        )?;
        let mut versions: Vec<String> = report
            .installs
            .iter()
            .filter(|install| {
                let identity = &install.manifest.identity;
                identity.tool == self.id()
                    && identity.platform == ctx.platform.to_string()
                    && identity.scope == InstallScope::Isolated
                    && install.install_root.join(".osdk-complete").is_file()
            })
            .map(|install| install.manifest.identity.version.clone())
            .collect();
        crate::version::sort_installed_versions(&mut versions);
        Ok(versions)
    }

    fn bin_paths(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<PathBuf>> {
        Ok(conda_bin_dirs(&conda_prefix_root(ctx, self.id(), tv)))
    }

    /// Commands this install publishes.
    ///
    /// A conda prefix holds the whole dependency closure, so its `bin`
    /// directories contain far more than the requested package: `conda:clang`
    /// unpacks 16 packages and its `bin` ends up with `xmllint`, `zstd` and the
    /// ICU tools alongside the compiler. Publishing all of them pollutes PATH
    /// and lets unrelated installs collide over names neither package is really
    /// about.
    ///
    /// During extraction, each package's `info/paths.json` is read from its
    /// own verified archive. A matched package with missing or unparseable
    /// `info/paths.json` has known empty ownership; it never inherits another
    /// package's record. The default
    /// is to publish the requested package's own commands. If it has none,
    /// commands owned by its direct `<package>-` dependencies are included.
    /// The merged paths are persisted in `.osdk-conda-paths.json`.
    ///
    /// Only an unavailable persisted ownership record retains the legacy
    /// whole-prefix fallback. An existing empty record publishes nothing and
    /// emits a recovery hint. Treating known empty ownership as "unknown" is
    /// what made `conda:m2-base` publish 251 msys commands -- `find`, `sort`,
    /// `ls`, `link` -- over the Windows commands of the same name. See
    /// docs/bugs/006.
    ///
    /// The closure's commands stay in the install manifest and are withheld at
    /// the shim layer rather than dropped here, so per-tool `shims.<tool>.expose`
    /// can still reach them. `osdk where --bins <tool>` prints both lists.
    fn bin_names(&self, ctx: &Ctx, tv: &ToolVersion) -> Result<Vec<String>> {
        let prefix = conda_prefix_root(ctx, self.id(), tv);
        if let Some(owned) = owned_bin_names(&prefix) {
            if owned.is_empty() {
                // Not an error: the install is fine and its commands are in the
                // manifest. But a tool that publishes nothing looks broken, so
                // name the reason and the way out instead of failing silently.
                //
                // The `-g` has to match the layer that selected this version.
                // A global install recovered by a project-level `config set`
                // works only inside that project; leaving it brings back the
                // empty published set. See docs/bugs/008.
                let hint = expose_command_hint(
                    &ctx.config,
                    self.id(),
                    &withheld_example(&prefix, &self.package).unwrap_or_else(|| "<command>".into()),
                );
                tracing::warn!(
                    tool = %self.id(),
                    package = %self.package,
                    "this conda package installs no commands of its own, so nothing was \
                     published; it is a metapackage whose tools belong to the packages it \
                     pulls in. Expose one explicitly with `{hint}` -- per-tool and additive, \
                     unlike the global `shims.include`, which is an allowlist over every tool \
                     and would withhold everything it does not name (docs/bugs/008)"
                );
            }
            return Ok(owned);
        }
        Ok(crate::backend::bin_names_in_dirs(&self.bin_paths(ctx, tv)?))
    }

    fn dynamic_install_identity(
        &self,
        ctx: &Ctx,
        tv: &ToolVersion,
    ) -> Result<Option<InstallIdentity>> {
        conda_installed_locator(ctx, self.id(), tv)
            .map(|locator| locator.map(|locator| locator.identity().clone()))
    }

    /// Validate a prefix the shim is about to expose.
    ///
    /// This does not delegate to the shared artifact validator, which rejects
    /// any symlink under the install root: conda packages legitimately ship
    /// them for versioned shared libraries (`lib/libz.so -> libz.so.1.2.13`),
    /// so the shared check would reject every correct Linux install. The
    /// properties that matter are still enforced -- the root must be this
    /// identity's canonical fingerprinted directory, and the receipt must
    /// describe the same closure the identity names.
    fn validate_dynamic_install(
        &self,
        ctx: &Ctx,
        _tv: &ToolVersion,
        install_root: &Path,
        identity: &InstallIdentity,
    ) -> Result<bool> {
        if identity.scope != InstallScope::Isolated
            || !install_root.join(".osdk-complete").is_file()
            || !DynamicToolManifest::manifest_path(install_root).is_file()
            || !conda_source_matches(ctx, self.id(), install_root)
        {
            return Ok(false);
        }
        let locator = InstallLocator::new(&ctx.dirs, identity.clone())?;
        if !locator.validates_existing_install_root(install_root) {
            return Ok(false);
        }
        let Some(receipt) = crate::pipeline::artifact_receipt_at(install_root) else {
            return Ok(false);
        };
        let expected_file = identity.materials.get("artifact-file");
        let expected_checksum = identity.materials.get("artifact-checksum");
        Ok(Some(&receipt.file_name) == expected_file
            && receipt.checksum.as_ref() == expected_checksum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    fn test_ctx(root: &Path) -> Ctx {
        channel_config::confine_config(root);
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
            cas: Arc::new(crate::store::Cas::new(dirs.store.clone())),
            dirs,
            platform: Platform::current(),
            config: crate::config::Config::default(),
            client: reqwest::Client::new(),
            show_progress: false,
        }
    }

    fn serve_bodies(bodies: Vec<Vec<u8>>) -> (Vec<String>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let urls = (0..bodies.len())
            .map(|index| format!("http://{address}/candidate-{index}"))
            .collect();
        let server = std::thread::spawn(move || {
            for body in bodies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        (urls, server)
    }

    /// Serve one body per request, in the order the caller will request them.
    ///
    /// Unlike [`serve_bodies`], the URL path is chosen by the caller: the
    /// archive file name decides the package format (`rattler` dispatches on the
    /// extension), so a `candidate-0` path would be rejected as unsupported.
    fn serve_named_bodies(bodies: Vec<(String, Vec<u8>)>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        let server = std::thread::spawn(move || {
            for (_name, body) in bodies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        (base, server)
    }

    /// One package in a minimal but real conda closure.
    #[cfg(feature = "install")]
    struct FixturePackage {
        name: &'static str,
        version: &'static str,
        depends: Vec<String>,
        /// `(relative path, contents, unix mode)`.
        files: Vec<(String, Vec<u8>, u32)>,
        /// The current package is still matched when it omits `info/paths.json`;
        /// a main package or selected direct component therefore contributes
        /// `Known(empty)`, not `Unknown`.
        include_paths_json: bool,
    }

    /// A platform-correct command path: Windows resolves commands by extension,
    /// Unix by the executable bit.
    #[cfg(feature = "install")]
    fn command_path(stem: &str) -> String {
        if cfg!(windows) {
            format!("bin/{stem}.exe")
        } else {
            format!("bin/{stem}")
        }
    }

    /// Build a `.tar.bz2` conda package with its own `info/paths.json`.
    ///
    /// This is what makes the test drive the real extraction path: each package
    /// overwrites the prefix's `info/paths.json` when it unpacks, so ownership
    /// has to be captured in the loop or it is lost.
    #[cfg(feature = "install")]
    fn build_conda_archive(package: &FixturePackage) -> Vec<u8> {
        use rattler_conda_types::compression_level::CompressionLevel;

        let staging = tempfile::tempdir().unwrap();
        let base = staging.path();
        let mut paths = Vec::new();
        let mut listed = Vec::new();
        for (relative, contents, mode) in &package.files {
            let path = base.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, contents).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(*mode)).unwrap();
            }
            #[cfg(not(unix))]
            let _ = mode;
            paths.push(path);
            listed.push(serde_json::json!({ "_path": relative.replace('\\', "/") }));
        }
        let info = base.join("info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(
            info.join("index.json"),
            serde_json::json!({
                "name": package.name,
                "version": package.version,
                "build": "h0",
            })
            .to_string(),
        )
        .unwrap();
        paths.push(info.join("index.json"));
        if package.include_paths_json {
            std::fs::write(
                info.join("paths.json"),
                serde_json::json!({ "paths": listed }).to_string(),
            )
            .unwrap();
            paths.push(info.join("paths.json"));
        }

        let mut bytes = Vec::new();
        rattler_package_streaming::write::write_tar_bz2_package(
            &mut bytes,
            base,
            &paths,
            CompressionLevel::Default,
            None,
            None,
        )
        .unwrap();
        bytes
    }

    /// Drive `materialize` over a real archive set and return the locator the
    /// closure resolves to.
    #[cfg(feature = "install")]
    async fn materialize_fixture(
        root: &Path,
        requested: &str,
        requested_version: &str,
        packages: &[&FixturePackage],
    ) -> (Vec<rattler_conda_types::RepoDataRecord>, InstallLocator) {
        use rattler_conda_types::{
            package::DistArchiveIdentifier, PackageName, PackageRecord, RepoDataRecord, Version,
        };
        use sha2::Digest as _;
        use std::str::FromStr as _;

        let mut bodies = Vec::new();
        let mut digests = Vec::new();
        for package in packages {
            let bytes = build_conda_archive(package);
            let digest = sha2::Sha256::digest(&bytes);
            let mut sha = [0u8; 32];
            sha.copy_from_slice(&digest);
            digests.push(sha);
            bodies.push((
                format!("{}-{}-h0.tar.bz2", package.name, package.version),
                bytes,
            ));
        }
        let (base_url, server) = serve_named_bodies(bodies);
        let records: Vec<RepoDataRecord> = packages
            .iter()
            .zip(digests)
            .map(|(package, sha)| {
                let mut record = PackageRecord::new(
                    PackageName::from_str(package.name).unwrap(),
                    Version::from_str(package.version).unwrap(),
                    "h0".to_string(),
                );
                record.depends = package.depends.clone();
                record.sha256 = Some(sha.into());
                let file_name = format!("{}-{}-h0.tar.bz2", package.name, package.version);
                RepoDataRecord {
                    package_record: record,
                    identifier: DistArchiveIdentifier::from_str(&file_name).unwrap(),
                    url: url::Url::parse(&format!("{base_url}/{file_name}")).unwrap(),
                    channel: None,
                }
            })
            .collect();

        let mut ctx = test_ctx(root);
        // No probe and no network ranking: the only URLs are the local ones.
        ctx.config.settings.offline = true;
        let backend = CondaBackend::from_id(requested).unwrap();
        let tv = ToolVersion::new(requested, requested_version);
        let locator = conda_install_locator(&ctx, requested, &tv, &records).unwrap();
        let prefix = locator.install_root().to_path_buf();
        std::fs::create_dir_all(&prefix).unwrap();
        backend
            .materialize(&ctx, &[], &records, &prefix)
            .await
            .unwrap();
        server.join().unwrap();
        (records, locator)
    }

    /// A stand-in for the installed `osdk-shim` launcher.
    ///
    /// `generate_shim` only needs a file to point at (a Unix symlink target, a
    /// Windows copy), and `remove_managed_shim` recognises it by link target or
    /// PE header. The `MZ` prefix makes the Windows launcher removable too.
    #[cfg(feature = "install")]
    fn install_fake_shim(dirs: &Dirs) -> std::path::PathBuf {
        let bin = dirs.data.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join(if cfg!(windows) {
            "osdk-shim.exe"
        } else {
            "osdk-shim"
        });
        std::fs::write(&path, b"MZfake-shim").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    /// Drive the shim layer over a finalized fixture exactly as `reshim` and the
    /// shim do: generate a shim for every command the shared predicate enables,
    /// then read the routing map the shim consults for its target.
    ///
    /// Returns the names a shim was generated for and the resolved owners.
    #[cfg(feature = "install")]
    fn shim_layer(
        ctx: &Ctx,
        manifest: &DynamicToolManifest,
        tool: &str,
        settings: &crate::config::ShimSettings,
    ) -> (
        Vec<String>,
        BTreeMap<String, Vec<crate::inventory::BinOwnerCandidate>>,
    ) {
        let shim_bin = install_fake_shim(&ctx.dirs);
        let mut generated = Vec::new();
        for bin in &manifest.bins {
            if crate::shim::shim_is_enabled_for(settings, tool, &bin.name, bin.owned) {
                crate::shim::generate_shim(&ctx.dirs, &bin.name, &shim_bin).unwrap();
                generated.push(bin.name.clone());
            }
        }
        let report = crate::shim::scan_dynamic_installs(ctx).unwrap();
        let owners = crate::shim::dynamic_bin_ownership_with_settings(&report, settings);
        (generated, owners)
    }

    /// The executable the real shim would run for `name`, resolved through the
    /// same validated-install path (`validated_dynamic_install`).
    #[cfg(all(feature = "install", unix))]
    fn routed_target(ctx: &Ctx, tool: &str, version: &str, name: &str) -> std::path::PathBuf {
        let request = crate::version::ToolRequest {
            backend: tool.to_string(),
            spec: crate::version::VersionSpec::parse(version),
            options: BTreeMap::new(),
        };
        let report = crate::shim::scan_dynamic_installs(ctx).unwrap();
        let install =
            crate::shim::validated_dynamic_install(ctx, &report, &request, version).unwrap();
        install
            .executable(name)
            .unwrap_or_else(|| panic!("`{name}` is not routed by the shim"))
    }

    /// Run a routed target and return its exit code and stdout.
    #[cfg(all(feature = "install", unix))]
    fn run_routed(path: &std::path::Path) -> (Option<i32>, String) {
        let output = std::process::Command::new(path)
            .arg("--version")
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    #[test]
    fn metadata_order_prefers_shards_but_retains_every_fallback() {
        let sources = vec![
            Source::mirror("mirror", "https://mirror.example/anaconda/cloud", 0),
            Source::official("anaconda", UPSTREAM_BASE),
            Source::mirror("other", "https://other.example/anaconda/cloud", 20),
        ];
        assert_eq!(
            CondaBackend::ordered_metadata_bases(&sources, false),
            [
                UPSTREAM_BASE,
                "https://mirror.example/anaconda/cloud",
                "https://other.example/anaconda/cloud",
            ]
        );
        assert_eq!(
            CondaBackend::ordered_metadata_bases(&sources, true),
            [
                "https://mirror.example/anaconda/cloud",
                UPSTREAM_BASE,
                "https://other.example/anaconda/cloud",
            ]
        );
    }

    #[test]
    fn conda_artifact_urls_are_rebased_across_ranked_sources() {
        let sources = vec![
            Source::mirror("mirror", "https://mirror.example/anaconda/cloud", 0),
            Source::official("anaconda", UPSTREAM_BASE),
        ];
        let original = url::Url::parse(
            "https://conda.anaconda.org/conda-forge/linux-64/clang-23.1.1-h1.conda",
        )
        .unwrap();
        assert_eq!(
            CondaBackend::artifact_urls(&sources, &original),
            [
                "https://mirror.example/anaconda/cloud/conda-forge/linux-64/clang-23.1.1-h1.conda",
                "https://conda.anaconda.org/conda-forge/linux-64/clang-23.1.1-h1.conda",
            ]
        );
    }

    #[tokio::test]
    async fn conda_package_download_falls_back_after_checksum_mismatch() {
        let good = b"verified conda package".to_vec();
        let temporary = tempfile::tempdir().unwrap();
        let expected = temporary.path().join("expected.conda");
        std::fs::write(&expected, &good).unwrap();
        let checksum =
            crate::pipeline::verify::hash_file(&expected, crate::pipeline::HashAlgo::Sha256)
                .unwrap();
        let (urls, server) = serve_bodies(vec![b"wrong bytes".to_vec(), good]);
        let archive = temporary.path().join("downloaded.conda");

        download_verified_conda_artifact(
            &test_ctx(temporary.path()),
            &urls,
            &archive,
            "downloaded.conda",
            &checksum,
        )
        .await
        .unwrap();
        server.join().unwrap();

        assert_eq!(std::fs::read(archive).unwrap(), b"verified conda package");
    }

    #[test]
    fn parses_a_package_id() {
        let backend = CondaBackend::from_id("conda:cuda-toolkit").expect("valid id");
        assert_eq!(backend.id(), "conda:cuda-toolkit");
        assert_eq!(backend.package(), "cuda-toolkit");
    }

    /// Subdirs use conda's spelling, and platforms conda-forge does not build
    /// for report that rather than solving to an empty set.
    #[test]
    fn maps_only_platforms_conda_actually_builds_for() {
        let cases = [
            (Os::Linux, Arch::X64, Some("linux-64")),
            (Os::Linux, Arch::Arm64, Some("linux-aarch64")),
            (Os::Macos, Arch::X64, Some("osx-64")),
            (Os::Macos, Arch::Arm64, Some("osx-arm64")),
            (Os::Windows, Arch::X64, Some("win-64")),
            // conda-forge publishes a real win-arm64 subdir; verified against
            // the live channel, which serves its repodata and carries clang.
            (Os::Windows, Arch::Arm64, Some("win-arm64")),
            // 32-bit is the real gap.
            (Os::Linux, Arch::X86, None),
        ];
        for (os, arch, expected) in cases {
            assert_eq!(
                subdir_for(Platform {
                    os,
                    arch,
                    libc: crate::platform::Libc::None,
                }),
                expected,
                "{os:?}/{arch:?}"
            );
        }
    }

    /// Channel order is solver priority, so it must survive parsing intact.
    /// `nvidia,conda-forge` is the combination CUDA needs on Windows, where
    /// conda-forge has no `cuda-toolkit` build at all.
    #[test]
    fn channel_order_is_preserved_and_duplicates_collapse_to_the_first() {
        let channels = parse_channels("nvidia, conda-forge ,nvidia").unwrap();
        let names: Vec<_> = channels.iter().map(ChannelRef::name).collect();
        assert_eq!(names, ["nvidia", "conda-forge"]);
    }

    /// A channel name becomes a URL path segment, so traversal and schemes are
    /// rejected instead of redirecting the download.
    #[test]
    fn channel_names_that_could_redirect_a_download_are_rejected() {
        for bad in [
            "",
            "..",
            ".",
            "conda forge",
            "https://evil.test/pkgs",
            "conda-forge/../../etc",
            "chan\nnel",
        ] {
            assert!(
                ChannelRef::parse(bad).is_err(),
                "`{bad}` should have been rejected"
            );
        }
        for good in ["conda-forge", "nvidia", "bioconda", "my_team", "pkgs.main"] {
            assert!(ChannelRef::parse(good).is_ok(), "`{good}` should be valid");
        }
    }

    #[test]
    fn an_empty_channel_list_is_an_error_rather_than_a_silent_default() {
        assert!(parse_channels("").is_err());
        assert!(parse_channels("  , ,  ").is_err());
    }

    /// A conda prefix has no single artifact, so identity is bound to a digest
    /// of the whole solved closure. Two solves that produced different builds
    /// must not collide on one install root, and the digest must not depend on
    /// the order the solver happened to return packages in.
    #[test]
    fn closure_digest_identifies_the_package_set_regardless_of_order() {
        use rattler_conda_types::{PackageRecord, RepoDataRecord, Version};
        use std::str::FromStr as _;

        let record = |name: &str, version: &str, sha: Option<[u8; 32]>| {
            let mut package = PackageRecord::new(
                rattler_conda_types::PackageName::from_str(name).unwrap(),
                Version::from_str(version).unwrap(),
                "h0".to_string(),
            );
            package.sha256 = sha.map(Into::into);
            RepoDataRecord {
                package_record: package,
                identifier: rattler_conda_types::package::DistArchiveIdentifier::from_str(
                    &format!("{name}-{version}-h0.conda"),
                )
                .unwrap(),
                url: url::Url::parse(&format!(
                    "https://conda.anaconda.org/conda-forge/win-64/{name}-{version}-h0.conda"
                ))
                .unwrap(),
                channel: None,
            }
        };

        let a = record("libfoo", "1.0", Some([1u8; 32]));
        let b = record("libbar", "2.0", Some([2u8; 32]));

        // Order must not matter: the same closure is the same prefix.
        assert_eq!(
            closure_digest(&[a.clone(), b.clone()]),
            closure_digest(&[b.clone(), a.clone()])
        );

        // A different build of the same version must not reuse the root.
        let rebuilt = record("libfoo", "1.0", Some([9u8; 32]));
        assert_ne!(
            closure_digest(&[a.clone(), b.clone()]),
            closure_digest(&[rebuilt, b.clone()])
        );

        // A different closure (one more package) is a different prefix.
        assert_ne!(
            closure_digest(&[a.clone(), b.clone()]),
            closure_digest(&[a, b, record("libbaz", "3.0", Some([3u8; 32]))])
        );
    }

    /// Channels are part of install identity, so the same package solved
    /// against different channel sets must occupy different prefixes rather
    /// than overwrite one another. Verified live on win-64: `cuda-nvcc` solves
    /// to a 27-package closure under `nvidia,conda-forge` and a 26-package one
    /// under `conda-forge` alone, and both prefixes coexist.
    #[test]
    fn channels_are_part_of_identity_so_different_sets_do_not_share_a_prefix() {
        let options =
            |channels: &str| BTreeMap::from([("channels".to_string(), channels.to_string())]);
        let id = crate::tool::ToolId::parse("conda:cuda-nvcc").unwrap();

        let with_nvidia =
            crate::tool::dynamic_identity_options(&id, &options("nvidia,conda-forge"))
                .unwrap()
                .into_map();
        let forge_only = crate::tool::dynamic_identity_options(&id, &options("conda-forge"))
            .unwrap()
            .into_map();
        assert_ne!(
            with_nvidia, forge_only,
            "channel set must change the identity projection"
        );

        // Order is solver priority, not a set: reversing it selects different
        // builds and must therefore be a different identity.
        let reversed = crate::tool::dynamic_identity_options(&id, &options("conda-forge,nvidia"))
            .unwrap()
            .into_map();
        assert_ne!(
            with_nvidia, reversed,
            "channel order is solver priority and must not be normalized away"
        );
    }
    /// `with` is part of install identity, and unlike `channels` it is a *set*.
    ///
    /// Both halves matter and they pull in opposite directions, which is why
    /// they are asserted together. Changing the set must change the identity, or
    /// adding `with` to an existing tool would either skip the reinstall or
    /// collide with the old prefix -- and the user would meet
    /// `conda_installed_locator`'s "ambiguous across multiple solved closures"
    /// error, which blames channels for something channels did not do.
    /// Reordering must *not* change it, or one request spelled two ways would
    /// install twice. See docs/conda-with-option-spec.zh-CN.md §2.5.
    #[test]
    fn with_is_part_of_identity_but_its_order_is_not() {
        let options = |packages: &str| BTreeMap::from([("with".to_string(), packages.to_string())]);
        let id = crate::tool::ToolId::parse("conda:m2-base").unwrap();
        let identity = |packages: &str| {
            crate::tool::dynamic_identity_options(&id, &options(packages))
                .unwrap()
                .into_map()
        };

        let bare = crate::tool::dynamic_identity_options(&id, &BTreeMap::new())
            .unwrap()
            .into_map();
        let with_make = identity("m2-make");
        assert_ne!(
            bare, with_make,
            "adding `with` must change the identity, or the new closure would reuse the old prefix"
        );
        assert_ne!(
            with_make,
            identity("m2-make,m2-diffutils"),
            "a different package set must be a different install"
        );

        // A set, not a priority list: these two spell the same request.
        assert_eq!(
            identity("m2-make,m2-diffutils"),
            identity("m2-diffutils,m2-make"),
            "`with` order must be normalized away so one request maps to one prefix"
        );
        // Duplicates and case are normalized for the same reason.
        assert_eq!(
            with_make,
            identity("m2-make,m2-make"),
            "a repeated package is redundancy, not a different install"
        );
        assert_eq!(
            with_make,
            identity("M2-Make"),
            "conda package names are lower-case by convention"
        );
    }

    /// The `with` packages must reach the solver, not merely parse.
    ///
    /// This is the assertion a string-level test cannot make: the option could
    /// canonicalize perfectly and still be dropped on the floor before
    /// `SolverTask::specs`, and the only visible symptom would be a prefix
    /// quietly missing the tools -- exactly the failure `with` exists to fix.
    /// `solve` needs network, so this drives the same accessor `solve` builds
    /// its spec list from.
    #[test]
    fn with_packages_are_handed_to_the_solver() {
        let backend = CondaBackend::from_id("conda:m2-base").unwrap();

        assert!(
            backend.with_packages(&BTreeMap::new()).unwrap().is_empty(),
            "no `with` option means the ordinary single-package solve"
        );

        let options = BTreeMap::from([("with".to_string(), "m2-diffutils,m2-make".to_string())]);
        assert_eq!(
            backend.with_packages(&options).unwrap(),
            vec!["m2-diffutils".to_string(), "m2-make".to_string()],
            "every `with` package must be handed to the solver as its own spec"
        );
    }

    /// A conda prefix holds the whole closure, so its bin directories carry
    /// far more than the package asked for. Ownership comes from the package's
    /// own `paths.json`, captured during extraction.
    #[test]
    fn only_the_requested_packages_commands_are_published() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = if cfg!(windows) {
            prefix.join("Library").join("bin")
        } else {
            prefix.join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();

        let executable = |name: &str| {
            let file = if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_string()
            };
            std::fs::write(bin.join(&file), b"").unwrap();
            file
        };
        // Two from the requested package, two dropped in by dependencies.
        let clang = executable("clang");
        let clang_cl = executable("clang-cl");
        executable("xmllint");
        executable("zstd");

        let relative = |file: &str| {
            let directory = if cfg!(windows) { "Library/bin" } else { "bin" };
            format!("{directory}/{file}")
        };
        write_owned_paths(
            prefix,
            &Ownership::Known(vec![relative(&clang), relative(&clang_cl)]),
        )
        .unwrap();

        let published = owned_bin_names(prefix).expect("ownership was recorded");
        assert_eq!(published, vec!["clang".to_string(), "clang-cl".to_string()]);
    }

    /// Without an ownership record the whole prefix is exposed: showing extra
    /// commands is recoverable, publishing none would make the install useless.
    #[test]
    fn a_prefix_without_an_ownership_record_falls_back_to_everything() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        assert_eq!(owned_bin_names(prefix), None);

        // `Unknown` must leave no file behind, so the fallback still applies.
        write_owned_paths(prefix, &Ownership::Unknown).unwrap();
        assert_eq!(owned_bin_names(prefix), None);
    }

    /// A recorded-but-empty ownership list is a determinate answer -- the
    /// requested package ships no commands of its own -- and must publish
    /// nothing rather than fall back to the whole prefix.
    ///
    /// This is the metapackage case. `conda:m2-base` installs three
    /// non-executable helper files and pulls its actual tools in as
    /// dependencies; conflating "owns nothing" with "ownership unknown" made it
    /// publish 251 msys commands, shadowing the Windows `find`, `sort`, `ls`
    /// and `link`. See docs/bugs/006.
    #[test]
    fn an_empty_ownership_record_publishes_nothing_instead_of_the_whole_prefix() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();

        // Populate the prefix so the fallback would have plenty to expose,
        // which is what makes this assertion meaningful.
        let bin = if cfg!(windows) {
            prefix.join("Library").join("usr").join("bin")
        } else {
            prefix.join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["find", "sort", "ls", "link"] {
            let file = if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_string()
            };
            std::fs::write(bin.join(file), b"").unwrap();
        }

        write_owned_paths(prefix, &Ownership::Known(Vec::new())).unwrap();
        assert_eq!(
            owned_bin_names(prefix),
            Some(Vec::new()),
            "an empty record must stay empty, not become the whole prefix"
        );
    }

    /// `Unknown` must actively clear a record an earlier install left behind;
    /// otherwise a stale list would be mistaken for this install's answer.
    #[test]
    fn unknown_ownership_clears_a_stale_record() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        write_owned_paths(prefix, &Ownership::Known(vec!["bin/tool".to_string()])).unwrap();
        assert!(prefix.join(OWNED_PATHS_FILE).exists());

        write_owned_paths(prefix, &Ownership::Unknown).unwrap();
        assert!(
            !prefix.join(OWNED_PATHS_FILE).exists(),
            "a stale record must not survive an install that established nothing"
        );
        assert_eq!(owned_bin_names(prefix), None);
    }

    /// The ownership flag `finalize_conda_install` writes into the manifest is
    /// derived exactly as that function derives it, across all three states.
    ///
    /// This is the assertion that maps to the real failure: with `m2-base` the
    /// record exists and is empty, so every command in the prefix must be
    /// marked unowned. The manifest still lists them -- withholding is a shim
    /// default, not deletion -- which is what keeps `[shims] include` working.
    /// See docs/bugs/006.
    #[test]
    fn manifest_ownership_marks_a_metapackages_commands_as_unowned() {
        // `finalize_conda_install` decides ownership as
        // `owned.map(|o| o.contains(name)).unwrap_or(true)`, where `owned` is
        // whatever `owned_bin_names` returns. Drive the real function so this
        // stays coupled to the product code rather than to a copy of it.
        let owned_by_request = |prefix: &std::path::Path, name: &str| {
            owned_bin_names(prefix)
                .map(|owned| owned.contains(&name.to_string()))
                .unwrap_or(true)
        };

        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = if cfg!(windows) {
            prefix.join("Library").join("usr").join("bin")
        } else {
            prefix.join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();
        let executable = |name: &str| {
            if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_string()
            }
        };
        for name in ["find", "sort", "ls", "link", "sh", "bash", "make"] {
            std::fs::write(bin.join(executable(name)), b"").unwrap();
        }

        // No record at all: ownership is unknown, so everything is kept.
        write_owned_paths(prefix, &Ownership::Unknown).unwrap();
        assert!(owned_by_request(prefix, "find"));

        // Empty record: the metapackage owns nothing, so no command is its own
        // and every one is withheld from shims by default.
        write_owned_paths(prefix, &Ownership::Known(Vec::new())).unwrap();
        for name in ["find", "sort", "ls", "link", "sh", "bash"] {
            assert!(
                !owned_by_request(prefix, name),
                "`{name}` must not be marked owned for a package that installs no commands"
            );
        }

        // Populated record: only the listed command is the package's own.
        let relative = if cfg!(windows) {
            "Library/usr/bin/make.exe"
        } else {
            "bin/make"
        };
        write_owned_paths(prefix, &Ownership::Known(vec![relative.to_string()])).unwrap();
        assert!(owned_by_request(prefix, "make"));
        assert!(!owned_by_request(prefix, "find"));
    }

    /// A manifest written before `owned` existed must load with every bin owned.
    ///
    /// The field is `#[serde(default = "owned_by_default")]` precisely so an
    /// upgrade from an earlier osdk does not turn a whole install into a
    /// closure-only prefix. Defaulting to `false` would withhold every command
    /// of that install until the user forced a reinstall, which is the failure
    /// this legacy-environment path has to avoid. See docs/bugs/006.
    #[test]
    fn a_legacy_manifest_without_the_owned_field_treats_every_bin_as_owned() {
        let temporary = tempfile::tempdir().unwrap();
        let identity = InstallIdentity::new(
            "conda:mysql",
            "8.0.33",
            "linux-64",
            InstallScope::Isolated,
            &BTreeMap::new(),
            Vec::new(),
            BTreeMap::from([(
                "artifact-file".to_string(),
                "conda-closure-16.json".to_string(),
            )]),
        )
        .unwrap();
        let mut manifest = DynamicToolManifest::from_identity(identity).unwrap();
        for name in ["mysql", "mysqladmin", "mysqld"] {
            manifest.bins.push(DynamicToolBin {
                name: name.to_string(),
                path: format!("bin/{name}"),
                owned: false,
            });
        }
        manifest.write_atomic(temporary.path()).unwrap();

        // Strip `owned` from every bin: the exact shape an earlier osdk wrote,
        // where the field did not exist and `skip_serializing_if` never ran.
        let path = DynamicToolManifest::manifest_path(temporary.path());
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for bin in json["bins"].as_array_mut().unwrap() {
            assert!(
                bin.as_object_mut().unwrap().remove("owned").is_some(),
                "the fixture must actually drop the field"
            );
        }
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();

        let loaded = DynamicToolManifest::load(temporary.path()).unwrap();
        assert_eq!(loaded.bins.len(), 3);
        for bin in &loaded.bins {
            assert!(
                bin.owned,
                "`{}` must stay owned so an old install keeps its commands",
                bin.name
            );
        }
    }

    /// `paths.json` lists every file a package installs, most of which are
    /// headers and libraries. Only what sits directly in a bin directory is a
    /// command; a file nested deeper merely lives there.
    #[test]
    fn only_files_directly_in_a_bin_directory_count_as_commands() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = if cfg!(windows) {
            prefix.join("Library").join("bin")
        } else {
            prefix.join("bin")
        };
        std::fs::create_dir_all(bin.join("nested")).unwrap();
        let file = if cfg!(windows) { "clang.exe" } else { "clang" };
        std::fs::write(bin.join(file), b"").unwrap();
        std::fs::write(bin.join("nested").join(file), b"").unwrap();

        let directory = if cfg!(windows) { "Library/bin" } else { "bin" };
        write_owned_paths(
            prefix,
            &Ownership::Known(vec![
                format!("{directory}/{file}"),
                format!("{directory}/nested/{file}"),
                "include/clang/Basic/Version.h".to_string(),
                "lib/libclang.so".to_string(),
            ]),
        )
        .unwrap();

        assert_eq!(
            owned_bin_names(prefix),
            Some(vec!["clang".to_string()]),
            "only the top-level bin entry is a command"
        );
    }

    /// Regression: `conda:ripgrep` on win-64 installs its executable to
    /// `bin\rg.exe`, not to `Scripts\` or the prefix root. An earlier revision
    /// listed only the three classic Windows locations, so a correctly
    /// installed tool appeared to export no commands. Every candidate must be
    /// searched on Windows, and only existing dirs may be returned.
    #[test]
    fn windows_prefixes_include_bin_not_just_the_classic_conda_locations() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::create_dir_all(root.join("bin")).unwrap();

        let dirs = conda_bin_dirs(root);
        assert!(
            dirs.contains(&root.join("bin")),
            "bin/ must be searched on every platform; got {dirs:?}"
        );
        // Non-existent candidates must not become dead PATH entries.
        assert!(!dirs.contains(&root.join("Scripts")));
        assert!(!dirs.contains(&root.join("Library").join("bin")));
    }

    /// Regression: every `m2-*` package installs into `Library\usr\bin`, which
    /// was missing from the candidate list. The install succeeded and then
    /// published nothing, which is the silent half of this failure mode:
    /// `osdk where --bins conda:m2-make` reported `published (0)` for a prefix
    /// whose `make.exe` was on disk the whole time. Verified against
    /// `conda:m2-make`, `conda:m2-bash` and `conda:m2-pkg-config` on win-64.
    #[cfg(windows)]
    #[test]
    fn windows_prefixes_include_the_msys2_and_mingw_library_directories() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let usr_bin = root.join("Library").join("usr").join("bin");
        let mingw_bin = root.join("Library").join("mingw-w64").join("bin");
        std::fs::create_dir_all(&usr_bin).unwrap();
        std::fs::create_dir_all(&mingw_bin).unwrap();

        let dirs = conda_bin_dirs(root);
        assert!(
            dirs.contains(&usr_bin),
            "m2-* packages live in Library\\usr\\bin; got {dirs:?}"
        );
        assert!(
            dirs.contains(&mingw_bin),
            "m2w64-* packages live in Library\\mingw-w64\\bin; got {dirs:?}"
        );
    }

    /// A prefix may carry one of several MSYS2 environments, and conda puts
    /// only the first match on PATH. Two of them are two incompatible runtimes,
    /// so exposing both would decide per command which one wins.
    #[cfg(windows)]
    #[test]
    fn only_the_first_msys2_environment_present_is_exposed() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let library = root.join("Library");
        // `ucrt64` outranks `mingw64` in conda's own order.
        std::fs::create_dir_all(library.join("mingw64").join("bin")).unwrap();
        std::fs::create_dir_all(library.join("ucrt64").join("bin")).unwrap();

        let dirs = conda_bin_dirs(root);
        assert!(dirs.contains(&library.join("ucrt64").join("bin")));
        assert!(
            !dirs.contains(&library.join("mingw64").join("bin")),
            "only the highest-priority MSYS2 env may be exposed; got {dirs:?}"
        );
    }

    /// The order is conda's activation order, which is what decides the winner
    /// when the same command name exists in two of these directories. A set
    /// with the right members in the wrong order still resolves incorrectly.
    #[cfg(windows)]
    #[test]
    fn windows_candidate_order_matches_conda_activation_order() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let library = root.join("Library");
        for directory in [
            library.join("ucrt64").join("bin"),
            library.join("mingw-w64").join("bin"),
            library.join("usr").join("bin"),
            library.join("bin"),
            root.join("Scripts"),
            root.join("bin"),
        ] {
            std::fs::create_dir_all(&directory).unwrap();
        }

        assert_eq!(
            conda_bin_dirs(root),
            vec![
                root.to_path_buf(),
                library.join("ucrt64").join("bin"),
                library.join("mingw-w64").join("bin"),
                library.join("usr").join("bin"),
                library.join("bin"),
                root.join("Scripts"),
                root.join("bin"),
            ]
        );
    }

    /// `bin_names` derives ownership by matching `paths.json` entries against
    /// the same directory list, so a directory missing from it is invisible
    /// twice over: absent from PATH and unattributable as a command.
    #[cfg(windows)]
    #[test]
    fn ownership_resolves_for_packages_installed_under_library_usr_bin() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = prefix.join("Library").join("usr").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("make.exe"), b"").unwrap();
        std::fs::write(bin.join("bash.exe"), b"").unwrap();

        write_owned_paths(
            prefix,
            &Ownership::Known(vec![
                "Library/usr/bin/make.exe".to_string(),
                "Library/usr/bin/bash.exe".to_string(),
            ]),
        )
        .unwrap();

        assert_eq!(
            owned_bin_names(prefix),
            Some(vec!["bash".to_string(), "make".to_string()]),
            "commands in Library\\usr\\bin must be attributable to their package"
        );
    }

    /// Regression: a bin directory holds libraries as well as commands, and
    /// `exe_stem` passes an unrecognised suffix through unchanged. conda-forge'
    /// `zstd` records `zstd.dll` and `libzstd.dll` beside `zstd.exe`, so the
    /// published set used to contain `zstd.dll` and `libzstd.dll` as command
    /// names and the shim layer would generate shims for libraries. Probed
    /// against a real win-64 prefix: `owned_bin_names` returned
    /// `["bashbug", "libzstd.dll", "zstd", "zstd.dll"]`.
    #[cfg(windows)]
    #[test]
    fn libraries_beside_a_command_are_not_themselves_commands() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = prefix.join("Library").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for file in ["zstd.exe", "zstd.dll", "libzstd.dll"] {
            std::fs::write(bin.join(file), b"").unwrap();
        }

        write_owned_paths(
            prefix,
            &Ownership::Known(vec![
                "Library/bin/zstd.exe".to_string(),
                "Library/bin/zstd.dll".to_string(),
                "Library/bin/libzstd.dll".to_string(),
            ]),
        )
        .unwrap();

        assert_eq!(
            owned_bin_names(prefix),
            Some(vec!["zstd".to_string()]),
            "a DLL beside an executable must not be published as a command"
        );
    }

    /// The same rule covers everything else a package drops in a bin
    /// directory. `m2-bash` installs the extensionless script `bashbug` into
    /// `Library\usr\bin`; on Windows it is not directly executable, and the
    /// directory scan already refuses it, so ownership must refuse it too or
    /// the two paths to a command name disagree.
    #[cfg(windows)]
    #[test]
    fn windows_ownership_matches_what_a_directory_scan_would_find() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = prefix.join("Library").join("usr").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for file in ["bash.exe", "bashbug", "msys-2.0.dll", "profile.ps1"] {
            std::fs::write(bin.join(file), b"").unwrap();
        }

        write_owned_paths(
            prefix,
            &Ownership::Known(vec![
                "Library/usr/bin/bash.exe".to_string(),
                "Library/usr/bin/bashbug".to_string(),
                "Library/usr/bin/msys-2.0.dll".to_string(),
                "Library/usr/bin/profile.ps1".to_string(),
            ]),
        )
        .unwrap();

        let owned = owned_bin_names(prefix).unwrap();
        assert_eq!(owned, vec!["bash".to_string()]);
        // The directory scan is the other half of the same decision; the two
        // must not disagree about what counts as a command.
        assert_eq!(
            owned,
            crate::backend::bin_names_in_dirs(&conda_bin_dirs(prefix)),
            "ownership and directory scan must agree on the command set"
        );
    }

    /// `.cmd` and `.bat` are executable on Windows just as `.exe` is, and the
    /// suffix is stripped from the published name so the shim carries the name
    /// a user actually types.
    #[cfg(windows)]
    #[test]
    fn windows_scripts_are_commands_and_lose_their_suffix() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let scripts = prefix.join("Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("pip.exe"), b"").unwrap();
        std::fs::write(scripts.join("activate.bat"), b"").unwrap();
        std::fs::write(scripts.join("wheel.cmd"), b"").unwrap();

        write_owned_paths(
            prefix,
            &Ownership::Known(vec![
                "Scripts/pip.exe".to_string(),
                "Scripts/activate.bat".to_string(),
                "Scripts/wheel.cmd".to_string(),
            ]),
        )
        .unwrap();

        assert_eq!(
            owned_bin_names(prefix),
            Some(vec![
                "activate".to_string(),
                "pip".to_string(),
                "wheel".to_string()
            ])
        );
    }

    /// Unix has no name-level test -- the mode bit is the real one -- and
    /// extensionless commands are the norm there, so the Windows extension
    /// filter must not leak onto it and silently publish nothing.
    #[cfg(unix)]
    #[test]
    fn unix_commands_need_no_extension() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::write(prefix.join("bin").join("make"), b"").unwrap();

        write_owned_paths(prefix, &Ownership::Known(vec!["bin/make".to_string()])).unwrap();

        assert_eq!(owned_bin_names(prefix), Some(vec!["make".to_string()]));
    }

    fn test_bin_dir(prefix: &Path) -> PathBuf {
        let bin = if cfg!(windows) {
            prefix.join("Library").join("bin")
        } else {
            prefix.join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();
        bin
    }

    fn test_executable(bin: &Path, name: &str) -> String {
        let file = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        std::fs::write(bin.join(&file), b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join(&file), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        file
    }

    /// A file that merely sits in `bin` is not a command. A metapackage may
    /// ship `bin/README` (0644) and still own no executable, so its direct
    /// same-prefix components' commands must be published.
    ///
    /// The trigger used to be `bin_names_from_paths(main_paths).is_empty()`,
    /// which counted `bin/README` as the command `README`, concluded the
    /// package had commands of its own, and withheld the component's real
    /// command. Moving the document to `share/doc/` "fixed" it, which is the
    /// tell that the check was about file placement rather than executability.
    /// See docs/bugs/006.
    #[test]
    fn a_non_executable_file_in_bin_does_not_suppress_component_commands() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = test_bin_dir(prefix);
        // The metapackage's own file: in a bin directory, but not executable.
        let readme = "README".to_string();
        std::fs::write(bin.join(&readme), b"").unwrap();
        // The component's real command.
        let metacmd = test_executable(&bin, "metacmd");

        let main_paths = vec![format!("{}/{readme}", test_bin_prefix())];
        let family_paths = vec![format!("{}/{metacmd}", test_bin_prefix())];

        let merged = merge_family_commands(prefix, main_paths.clone(), family_paths);
        write_owned_paths(prefix, &merged).unwrap();

        // The merged record carries both paths; the executable is what matters.
        // On Windows the extension filter drops `README` from the bare names,
        // so only assert the component is present.
        assert!(
            owned_bin_names(prefix)
                .expect("ownership was recorded")
                .contains(&"metacmd".to_string()),
            "the component command must be in the ownership record"
        );
        assert_eq!(
            existing_command_names(prefix, &main_paths),
            Vec::<String>::new(),
            "a non-executable file in bin is not a command of its own"
        );
        assert_eq!(
            existing_command_names(prefix, &[format!("{}/{metacmd}", test_bin_prefix())]),
            vec!["metacmd".to_string()]
        );
    }

    /// The counterpart: a package that really does ship an executable keeps
    /// exactly its own set and is not widened.
    #[test]
    fn an_executable_in_bin_keeps_the_package_unwident() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = test_bin_dir(prefix);
        let own = test_executable(&bin, "owncmd");
        let component = test_executable(&bin, "metacmd");

        let main_paths = vec![format!("{}/{own}", test_bin_prefix())];
        let family_paths = vec![format!("{}/{component}", test_bin_prefix())];

        let merged = merge_family_commands(prefix, main_paths, family_paths);
        assert_eq!(
            merged,
            Ownership::Known(vec![format!("{}/{own}", test_bin_prefix())]),
            "a package with a real command of its own must not be widened"
        );
    }

    fn test_bin_prefix() -> &'static str {
        if cfg!(windows) {
            "Library/bin"
        } else {
            "bin"
        }
    }

    /// `mysql` owns 41 non-bin files and no commands; the commands users expect
    /// (`mysqld`, `mysql`, `mysqladmin`) belong to its direct components
    /// `mysql-server` and `mysql-client`. The trigger is the empty command set,
    /// not an empty `paths.json` array. See docs/bugs/006.
    #[test]
    fn family_components_supply_commands_when_the_package_has_none() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = test_bin_dir(prefix);
        let mysqld = test_executable(&bin, "mysqld");
        let mysql = test_executable(&bin, "mysql");

        let main_paths = vec![
            "info/index.json".to_string(),
            "share/doc/mysql/README".to_string(),
        ];
        let family_paths = vec![
            format!("{}/{mysqld}", test_bin_prefix()),
            format!("{}/{mysql}", test_bin_prefix()),
        ];

        write_owned_paths(
            prefix,
            &merge_family_commands(prefix, main_paths, family_paths),
        )
        .unwrap();

        assert_eq!(
            owned_bin_names(prefix),
            Some(vec!["mysql".to_string(), "mysqld".to_string()])
        );
    }

    /// A package that already ships commands of its own (`postgresql`, `ruff`)
    /// keeps exactly that set; its components' commands are not added.
    #[test]
    fn family_commands_do_not_widen_a_package_that_has_its_own() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = test_bin_dir(prefix);
        let postgres = test_executable(&bin, "postgres");
        let psql = test_executable(&bin, "psql");

        let main_paths = vec![format!("{}/{postgres}", test_bin_prefix())];
        let family_paths = vec![format!("{}/{psql}", test_bin_prefix())];

        write_owned_paths(
            prefix,
            &merge_family_commands(prefix, main_paths, family_paths),
        )
        .unwrap();

        assert_eq!(owned_bin_names(prefix), Some(vec!["postgres".to_string()]));
    }

    /// A metapackage with no components is still a determinate empty answer,
    /// not the whole-prefix fallback.
    #[test]
    fn a_package_without_commands_and_without_components_stays_empty() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = test_bin_dir(prefix);
        test_executable(&bin, "find");

        write_owned_paths(
            prefix,
            &merge_family_commands(prefix, vec!["info/index.json".to_string()], Vec::new()),
        )
        .unwrap();

        assert_eq!(owned_bin_names(prefix), Some(Vec::new()));
    }

    /// The persisted record must be identical regardless of the order the
    /// closure unpacked in.
    #[test]
    fn family_capture_does_not_depend_on_extraction_order() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let bin = test_bin_dir(prefix);
        let first = test_executable(&bin, "first");
        let second = test_executable(&bin, "second");
        let main = vec!["info/index.json".to_string()];
        let a = format!("{}/{first}", test_bin_prefix());
        let b = format!("{}/{second}", test_bin_prefix());

        let forward = merge_family_commands(prefix, main.clone(), vec![a.clone(), b.clone()]);
        let reverse = merge_family_commands(prefix, main, vec![b, a]);
        assert_eq!(forward, reverse);
    }

    /// Only the solved main package's direct `depends` decide which components
    /// are published. A transitive package that happens to share the prefix is
    /// not in that list, and a dependency outside `<package>-` (`m2-base` ->
    /// `m2-coreutils`) never qualifies.
    #[cfg(feature = "install")]
    #[test]
    fn family_package_names_keeps_only_direct_components() {
        let depends = vec![
            "mysql-server >=8.0.33,<8.1.0a0".to_string(),
            "mysql-client >=8.0.33,<8.1.0a0".to_string(),
            "openssl >=3.0.0".to_string(),
            "libgcc-ng >=12".to_string(),
        ];
        let family = family_package_names("mysql", &depends);
        assert_eq!(
            family,
            ["mysql-client", "mysql-server"]
                .into_iter()
                .map(String::from)
                .collect()
        );
        assert!(!family.contains("mysql-server-extra"));

        let family = family_package_names("m2-base", &["m2-coreutils >=1".to_string()]);
        assert!(
            family.is_empty(),
            "a dependency outside `<package>-` never qualifies"
        );
    }

    /// The negative matrix for `materialize`: a direct same-prefix component is
    /// published, a transitive same-prefix package and a non-prefix dependency
    /// (including one shipping a program named like the requested package) are
    /// not. These are real archives unpacked through the production loop, not
    /// hand-assembled path arrays, so the test covers the capture that actually
    /// decides ownership.
    #[cfg(feature = "install")]
    fn family_fixture() -> (
        FixturePackage,
        FixturePackage,
        FixturePackage,
        FixturePackage,
    ) {
        let main = FixturePackage {
            name: "reviewmeta",
            version: "1.0.0",
            // `reviewmeta-core` is a direct component; `otherdep` is not.
            depends: vec![
                "reviewmeta-core >=1.0.0".to_string(),
                "otherdep >=1.0.0".to_string(),
            ],
            // A non-bin document and a non-executable file that merely sits in
            // `bin`: neither is a command, so the component must still publish.
            files: vec![
                (
                    "share/doc/reviewmeta/README".to_string(),
                    b"doc".to_vec(),
                    0o644,
                ),
                ("bin/README".to_string(), b"doc".to_vec(), 0o644),
            ],
            include_paths_json: true,
        };
        let core = FixturePackage {
            name: "reviewmeta-core",
            version: "1.0.0",
            // `reviewmeta-extra` is only reachable transitively through here.
            depends: vec!["reviewmeta-extra >=1.0.0".to_string()],
            files: vec![
                (
                    command_path("metacmd"),
                    b"#!/bin/sh\necho reviewmeta-metacmd\n".to_vec(),
                    0o755,
                ),
                ("bin/core-note".to_string(), b"note".to_vec(), 0o644),
            ],
            include_paths_json: true,
        };
        let extra = FixturePackage {
            name: "reviewmeta-extra",
            version: "1.0.0",
            depends: Vec::new(),
            files: vec![(command_path("extra"), b"#!/bin/sh\n".to_vec(), 0o755)],
            include_paths_json: true,
        };
        let otherdep = FixturePackage {
            name: "otherdep",
            version: "1.0.0",
            depends: Vec::new(),
            files: vec![
                (command_path("othertool"), b"#!/bin/sh\n".to_vec(), 0o755),
                // Same name as the requested package, but shipped by a package
                // that is not one of its components: it must stay withheld.
                (command_path("reviewmeta"), b"#!/bin/sh\n".to_vec(), 0o755),
            ],
            include_paths_json: true,
        };
        (main, core, extra, otherdep)
    }

    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_publishes_only_the_direct_components_commands() {
        let (main, core, extra, otherdep) = family_fixture();
        let temporary = tempfile::tempdir().unwrap();
        let (records, locator) = materialize_fixture(
            temporary.path(),
            "conda:reviewmeta",
            "1.0.0",
            &[&main, &core, &extra, &otherdep],
        )
        .await;
        assert_eq!(records.len(), 4);
        let prefix = locator.install_root();

        let mut expected = vec![
            "bin/README".to_string(),
            "share/doc/reviewmeta/README".to_string(),
            command_path("metacmd"),
            "bin/core-note".to_string(),
        ];
        expected.sort();
        assert_eq!(
            owned_paths(prefix),
            Some(expected),
            "only the main package and its direct same-prefix component own paths"
        );

        finalize_conda_install(&locator).unwrap();
        let manifest = DynamicToolManifest::load(prefix).unwrap();
        let bins: Vec<(String, String, bool)> = manifest
            .bins
            .iter()
            .map(|bin| (bin.name.clone(), bin.path.clone(), bin.owned))
            .collect();
        assert_eq!(
            bins,
            vec![
                ("extra".to_string(), command_path("extra"), false),
                ("metacmd".to_string(), command_path("metacmd"), true),
                ("othertool".to_string(), command_path("othertool"), false),
                ("reviewmeta".to_string(), command_path("reviewmeta"), false),
            ],
            "the manifest lists the whole prefix, owns only the component command, and points each at its own file"
        );

        // Generation and the reconciliation pass share this predicate.
        let settings = crate::config::ShimSettings::default();
        assert!(crate::shim::shim_is_enabled_for(
            &settings,
            "conda:reviewmeta",
            "metacmd",
            true
        ));
        for withheld in ["extra", "othertool", "reviewmeta"] {
            assert!(
                !crate::shim::shim_is_enabled_for(&settings, "conda:reviewmeta", withheld, false),
                "`{withheld}` is a closure command and must be withheld by default"
            );
        }

        // `expose` lifts one withheld command; `exclude` still trims an owned
        // one. Both are the settings the user is told to use in the recovery
        // hint, so they are exercised on the manifest's real `owned` flags.
        let exposed = crate::config::ShimSettings {
            expose: vec!["extra".to_string()],
            ..Default::default()
        };
        assert!(crate::shim::shim_is_enabled_for(
            &exposed,
            "conda:reviewmeta",
            "extra",
            false
        ));
        let trimmed = crate::config::ShimSettings {
            exclude: vec!["metacmd".to_string()],
            ..Default::default()
        };
        assert!(!crate::shim::shim_is_enabled_for(
            &trimmed,
            "conda:reviewmeta",
            "metacmd",
            true
        ));

        // Drive the real shim layer over the finalized prefix: generation,
        // routing and reclamation. A `bin/README` (0644) on the main package
        // must not stop the component command from being published and routed.
        let ctx = test_ctx(temporary.path());
        let (generated, owners) = shim_layer(&ctx, &manifest, "conda:reviewmeta", &settings);
        assert_eq!(
            generated,
            vec!["metacmd".to_string()],
            "only the component command gets a default shim"
        );
        let expected_target = prefix.join(command_path("metacmd"));
        assert_eq!(
            owners
                .get("metacmd")
                .and_then(|candidates| candidates.first())
                .map(|candidate| candidate.absolute_path()),
            Some(expected_target.clone()),
            "the shim routes `metacmd` to the component's own file"
        );
        for withheld in ["extra", "othertool", "reviewmeta"] {
            assert!(
                !owners.contains_key(withheld),
                "`{withheld}` is not routed by the default shim layer"
            );
            assert!(
                !ctx.dirs.shims().join(withheld).exists(),
                "`{withheld}` must not get a default shim"
            );
        }
        assert!(ctx.dirs.shims().join("metacmd").exists());
        #[cfg(unix)]
        {
            let routed = routed_target(&ctx, "conda:reviewmeta", "1.0.0", "metacmd");
            assert_eq!(routed, expected_target.canonicalize().unwrap());
            let (code, stdout) = run_routed(&routed);
            assert_eq!(code, Some(0), "the routed component command must run");
            assert!(
                stdout.contains("reviewmeta-metacmd"),
                "the shim runs the component's own program: {stdout}"
            );
        }
        // Reclamation uses the same generated shape, so `reshim` can drop it.
        assert!(
            crate::shim::remove_managed_shim(&ctx.dirs, "metacmd").unwrap(),
            "the generated shim is recognised for removal"
        );
        assert!(!ctx.dirs.shims().join("metacmd").exists());

        // `expose` recovers one withheld closure command through the same
        // generation and routing path, without widening the other withheld
        // names. `exclude` then reclaims the owned command.
        let (exposed_generated, exposed_owners) =
            shim_layer(&ctx, &manifest, "conda:reviewmeta", &exposed);
        assert!(
            exposed_generated.contains(&"extra".to_string()),
            "`expose` adds the withheld command: {exposed_generated:?}"
        );
        assert_eq!(
            exposed_owners
                .get("extra")
                .and_then(|candidates| candidates.first())
                .map(|candidate| candidate.absolute_path()),
            Some(prefix.join(command_path("extra"))),
            "the exposed command routes to the prefix"
        );
        for withheld in ["othertool", "reviewmeta"] {
            assert!(!exposed_owners.contains_key(withheld));
            assert!(!ctx.dirs.shims().join(withheld).exists());
        }
        assert!(crate::shim::remove_managed_shim(&ctx.dirs, "extra").unwrap());
        assert!(crate::shim::remove_managed_shim(&ctx.dirs, "metacmd").unwrap());
        let (trimmed_generated, _) = shim_layer(&ctx, &manifest, "conda:reviewmeta", &trimmed);
        assert!(
            trimmed_generated.is_empty(),
            "`exclude` reclaims the only owned command: {trimmed_generated:?}"
        );
        assert!(!ctx.dirs.shims().join("metacmd").exists());
    }

    /// The capture runs immediately after each package unpacks, so reversing
    /// the closure must not change the recorded ownership.
    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_ownership_does_not_depend_on_extraction_order() {
        let (main, core, extra, otherdep) = family_fixture();
        let forward = tempfile::tempdir().unwrap();
        let (_, forward_locator) = materialize_fixture(
            forward.path(),
            "conda:reviewmeta",
            "1.0.0",
            &[&main, &core, &extra, &otherdep],
        )
        .await;
        let reverse = tempfile::tempdir().unwrap();
        let (_, reverse_locator) = materialize_fixture(
            reverse.path(),
            "conda:reviewmeta",
            "1.0.0",
            &[&otherdep, &extra, &core, &main],
        )
        .await;

        assert!(owned_paths(forward_locator.install_root()).is_some());
        assert_eq!(
            owned_paths(forward_locator.install_root()),
            owned_paths(reverse_locator.install_root())
        );

        // The order must not change what the shim layer publishes or routes
        // either, not just the recorded path list.
        finalize_conda_install(&forward_locator).unwrap();
        finalize_conda_install(&reverse_locator).unwrap();
        let forward_manifest = DynamicToolManifest::load(forward_locator.install_root()).unwrap();
        let reverse_manifest = DynamicToolManifest::load(reverse_locator.install_root()).unwrap();
        let bins_of = |manifest: &DynamicToolManifest| -> Vec<(String, String, bool)> {
            manifest
                .bins
                .iter()
                .map(|bin| (bin.name.clone(), bin.path.clone(), bin.owned))
                .collect()
        };
        let forward_bins = bins_of(&forward_manifest);
        assert_eq!(forward_bins, bins_of(&reverse_manifest));
        assert_eq!(
            forward_bins,
            vec![
                ("extra".to_string(), command_path("extra"), false),
                ("metacmd".to_string(), command_path("metacmd"), true),
                ("othertool".to_string(), command_path("othertool"), false),
                ("reviewmeta".to_string(), command_path("reviewmeta"), false),
            ],
            "the manifest records the same routed targets and ownership in either order"
        );

        let settings = crate::config::ShimSettings::default();
        let forward_ctx = test_ctx(forward.path());
        let reverse_ctx = test_ctx(reverse.path());
        let (forward_generated, forward_owners) = shim_layer(
            &forward_ctx,
            &forward_manifest,
            "conda:reviewmeta",
            &settings,
        );
        let (reverse_generated, reverse_owners) = shim_layer(
            &reverse_ctx,
            &reverse_manifest,
            "conda:reviewmeta",
            &settings,
        );
        assert_eq!(forward_generated, reverse_generated);
        assert_eq!(forward_generated, vec!["metacmd".to_string()]);
        let target = |owners: &BTreeMap<String, Vec<crate::inventory::BinOwnerCandidate>>| {
            owners
                .get("metacmd")
                .and_then(|candidates| candidates.first())
                .map(|candidate| {
                    candidate
                        .absolute_path()
                        .strip_prefix(&candidate.install_root)
                        .unwrap()
                        .to_path_buf()
                })
        };
        assert_eq!(target(&forward_owners), target(&reverse_owners));
        assert_eq!(
            target(&forward_owners),
            Some(std::path::PathBuf::from(command_path("metacmd")))
        );

        // Both orders generate the same shim, route it to the same program and
        // reclaim it the same way. The routed run proves the target is the
        // component's own executable, not a closure name that merely exists.
        for ctx in [&forward_ctx, &reverse_ctx] {
            assert!(ctx.dirs.shims().join("metacmd").exists());
        }
        #[cfg(unix)]
        {
            for ctx in [&forward_ctx, &reverse_ctx] {
                let routed = routed_target(ctx, "conda:reviewmeta", "1.0.0", "metacmd");
                let (code, stdout) = run_routed(&routed);
                assert_eq!(code, Some(0), "the routed component command must run");
                assert!(
                    stdout.contains("reviewmeta-metacmd"),
                    "the shim runs the component's own program: {stdout}"
                );
            }
        }
        for ctx in [&forward_ctx, &reverse_ctx] {
            assert!(
                crate::shim::remove_managed_shim(&ctx.dirs, "metacmd").unwrap(),
                "the generated shim is recognised for removal"
            );
            assert!(!ctx.dirs.shims().join("metacmd").exists());
        }
    }

    /// A package that ships a command of its own is not widened: the
    /// component's command stays in the manifest but is not owned.
    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_does_not_widen_a_package_that_has_its_own_command() {
        let main = FixturePackage {
            name: "postgresql",
            version: "16.16",
            depends: vec!["postgresql-core >=16.16".to_string()],
            files: vec![(
                command_path("postgres"),
                b"#!/bin/sh\necho postgres-main\n".to_vec(),
                0o755,
            )],
            include_paths_json: true,
        };
        let component = FixturePackage {
            name: "postgresql-core",
            version: "16.16",
            depends: Vec::new(),
            files: vec![(command_path("pgcomponent"), b"#!/bin/sh\n".to_vec(), 0o755)],
            include_paths_json: true,
        };
        let temporary = tempfile::tempdir().unwrap();
        let (_, locator) = materialize_fixture(
            temporary.path(),
            "conda:postgresql",
            "16.16",
            &[&main, &component],
        )
        .await;
        let prefix = locator.install_root();
        assert_eq!(
            owned_paths(prefix),
            Some(vec![command_path("postgres")]),
            "a package with a command of its own keeps exactly its own paths"
        );

        finalize_conda_install(&locator).unwrap();
        let manifest = DynamicToolManifest::load(prefix).unwrap();
        let bins: Vec<(String, bool)> = manifest
            .bins
            .iter()
            .map(|bin| (bin.name.clone(), bin.owned))
            .collect();
        assert_eq!(
            bins,
            vec![
                ("pgcomponent".to_string(), false),
                ("postgres".to_string(), true),
            ]
        );

        // The control case: a main package that really does have an executable
        // command keeps exactly that command. The component's command is
        // listed but never routed.
        let ctx = test_ctx(temporary.path());
        let settings = crate::config::ShimSettings::default();
        let (generated, owners) = shim_layer(&ctx, &manifest, "conda:postgresql", &settings);
        assert_eq!(generated, vec!["postgres".to_string()]);
        let expected_target = prefix.join(command_path("postgres"));
        assert_eq!(
            owners
                .get("postgres")
                .and_then(|candidates| candidates.first())
                .map(|candidate| candidate.absolute_path()),
            Some(expected_target.clone())
        );
        assert!(!owners.contains_key("pgcomponent"));
        assert!(!ctx.dirs.shims().join("pgcomponent").exists());
        #[cfg(unix)]
        {
            let routed = routed_target(&ctx, "conda:postgresql", "16.16", "postgres");
            assert_eq!(routed, expected_target.canonicalize().unwrap());
            let (code, stdout) = run_routed(&routed);
            assert_eq!(code, Some(0));
            assert!(stdout.contains("postgres-main"), "{stdout}");
        }
    }

    /// Never seeing the requested package is `Unknown`: no record is written,
    /// and the reader keeps its whole-prefix fallback.
    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_without_the_main_record_stays_unknown() {
        let (_, _, extra, otherdep) = family_fixture();
        let temporary = tempfile::tempdir().unwrap();
        let (_, locator) = materialize_fixture(
            temporary.path(),
            "conda:reviewmeta",
            "1.0.0",
            &[&otherdep, &extra],
        )
        .await;
        assert_eq!(
            owned_paths(locator.install_root()),
            None,
            "a closure that never unpacks the requested package cannot report ownership"
        );

        // Unknown keeps the old whole-prefix fallback: with no record at all,
        // every command in the prefix is treated as the package's own, so the
        // shim layer publishes them all.
        finalize_conda_install(&locator).unwrap();
        let manifest = DynamicToolManifest::load(locator.install_root()).unwrap();
        for name in ["extra", "othertool", "reviewmeta"] {
            let bin = manifest
                .bins
                .iter()
                .find(|bin| bin.name == name)
                .unwrap_or_else(|| panic!("`{name}` is in the prefix"));
            assert!(bin.owned, "Unknown treats `{name}` as owned");
        }
        let ctx = test_ctx(temporary.path());
        let settings = crate::config::ShimSettings::default();
        let (generated, owners) = shim_layer(&ctx, &manifest, "conda:reviewmeta", &settings);
        for name in ["extra", "othertool", "reviewmeta"] {
            assert!(
                generated.contains(&name.to_string()),
                "Unknown generates a shim for `{name}`"
            );
            assert!(
                owners.contains_key(name),
                "Unknown routes `{name}` to the prefix"
            );
        }
    }

    /// Seeing the package but finding no usable `info/paths.json` is
    /// `Known(empty)`, not `Unknown`: the package was matched, so the answer is
    /// "it owns nothing", which must not fall back to the whole prefix. A
    /// non-family dependency's command in the same prefix stays withheld.
    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_without_the_package_paths_records_known_empty() {
        let (_, _, _, otherdep) = family_fixture();
        let main = FixturePackage {
            name: "reviewmeta",
            version: "1.0.0",
            depends: vec!["otherdep >=1.0.0".to_string()],
            files: vec![(
                "share/doc/reviewmeta/README".to_string(),
                b"doc".to_vec(),
                0o644,
            )],
            include_paths_json: false,
        };
        let temporary = tempfile::tempdir().unwrap();
        let (_, locator) = materialize_fixture(
            temporary.path(),
            "conda:reviewmeta",
            "1.0.0",
            &[&main, &otherdep],
        )
        .await;
        assert_eq!(
            owned_paths(locator.install_root()),
            Some(Vec::new()),
            "a matched package without paths.json is a determinate empty answer"
        );

        finalize_conda_install(&locator).unwrap();
        let manifest = DynamicToolManifest::load(locator.install_root()).unwrap();
        for name in ["othertool", "reviewmeta"] {
            let bin = manifest
                .bins
                .iter()
                .find(|bin| bin.name == name)
                .unwrap_or_else(|| panic!("`{name}` is in the prefix"));
            assert!(
                !bin.owned,
                "Known(empty) withholds `{name}`, unlike the Unknown fallback"
            );
        }
        let ctx = test_ctx(temporary.path());
        let settings = crate::config::ShimSettings::default();
        let (generated, owners) = shim_layer(&ctx, &manifest, "conda:reviewmeta", &settings);
        assert!(
            generated.is_empty(),
            "Known(empty) publishes no shim: {generated:?}"
        );
        assert!(owners.is_empty(), "Known(empty) routes nothing: {owners:?}");
    }

    /// The same record-less main package, but with the non-family dependency
    /// unpacked first. The capture has to read the main package's own archive:
    /// reading the shared prefix would pick up `otherdep`'s record and publish
    /// its commands as the main package's own.
    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_without_the_main_record_does_not_inherit_the_previous_package() {
        let (_, _, _, otherdep) = family_fixture();
        let main = FixturePackage {
            name: "reviewmeta",
            version: "1.0.0",
            depends: vec!["otherdep >=1.0.0".to_string()],
            files: vec![(
                "share/doc/reviewmeta/README".to_string(),
                b"doc".to_vec(),
                0o644,
            )],
            include_paths_json: false,
        };
        let temporary = tempfile::tempdir().unwrap();
        // `otherdep` unpacks first, so its `info/paths.json` is what a
        // prefix-reading capture would find when the main package lands.
        let (_, locator) = materialize_fixture(
            temporary.path(),
            "conda:reviewmeta",
            "1.0.0",
            &[&otherdep, &main],
        )
        .await;
        let prefix = locator.install_root();
        assert_eq!(
            owned_paths(prefix),
            Some(Vec::new()),
            "a record-less main package owns nothing, not the previous package's files"
        );

        finalize_conda_install(&locator).unwrap();
        let manifest = DynamicToolManifest::load(prefix).unwrap();
        for name in ["othertool", "reviewmeta"] {
            let bin = manifest
                .bins
                .iter()
                .find(|bin| bin.name == name)
                .unwrap_or_else(|| panic!("`{name}` is in the prefix"));
            assert!(
                !bin.owned,
                "`{name}` belongs to otherdep and must stay withheld"
            );
        }
        let ctx = test_ctx(temporary.path());
        let settings = crate::config::ShimSettings::default();
        let (generated, owners) = shim_layer(&ctx, &manifest, "conda:reviewmeta", &settings);
        assert!(
            generated.is_empty(),
            "Known(empty) publishes no shim: {generated:?}"
        );
        assert!(owners.is_empty(), "Known(empty) routes nothing: {owners:?}");
    }

    /// A direct component that omits `info/paths.json` contributes nothing,
    /// even when an unrelated dependency was unpacked first. Reading the shared
    /// prefix here would hand the component that dependency's record, and the
    /// metapackage would publish commands it does not own.
    #[cfg(feature = "install")]
    #[tokio::test]
    async fn materialize_without_a_component_record_does_not_inherit_the_previous_package() {
        let (main, _, _, _) = family_fixture();
        let component = FixturePackage {
            name: "reviewmeta-core",
            version: "1.0.0",
            depends: Vec::new(),
            files: vec![(command_path("metacmd"), b"#!/bin/sh\n".to_vec(), 0o755)],
            include_paths_json: false,
        };
        let otherdep = FixturePackage {
            name: "zzother",
            version: "1.0.0",
            depends: Vec::new(),
            files: vec![
                (command_path("othertool"), b"#!/bin/sh\n".to_vec(), 0o755),
                (command_path("reviewmeta"), b"#!/bin/sh\n".to_vec(), 0o755),
            ],
            include_paths_json: true,
        };
        for packages in [
            [&otherdep, &component, &main],
            [&component, &otherdep, &main],
        ] {
            let temporary = tempfile::tempdir().unwrap();
            let (_, locator) =
                materialize_fixture(temporary.path(), "conda:reviewmeta", "1.0.0", &packages).await;
            let prefix = locator.install_root();
            assert_eq!(
                owned_paths(prefix),
                Some(vec![
                    "bin/README".to_string(),
                    "share/doc/reviewmeta/README".to_string(),
                ]),
                "only the main package's own paths are owned"
            );

            finalize_conda_install(&locator).unwrap();
            let manifest = DynamicToolManifest::load(prefix).unwrap();
            for name in ["metacmd", "othertool", "reviewmeta"] {
                let bin = manifest
                    .bins
                    .iter()
                    .find(|bin| bin.name == name)
                    .unwrap_or_else(|| panic!("`{name}` is in the prefix"));
                assert!(
                    !bin.owned,
                    "`{name}` must stay withheld: the record-less component owns nothing"
                );
            }
            let ctx = test_ctx(temporary.path());
            let settings = crate::config::ShimSettings::default();
            let (generated, owners) = shim_layer(&ctx, &manifest, "conda:reviewmeta", &settings);
            assert!(
                generated.is_empty(),
                "no default shim is generated: {generated:?}"
            );
            assert!(owners.is_empty(), "nothing is routed: {owners:?}");
        }
    }

    /// The archive reader understands both conda layouts. Real conda-forge
    /// packages are `.conda`, whose `info/paths.json` lives in a separate
    /// `info-*.tar.zst` member; the fixture archives elsewhere in this module
    /// are `.tar.bz2`, so this covers the other member layout directly.
    #[cfg(feature = "install")]
    #[test]
    fn the_paths_record_is_read_from_a_dot_conda_archive_too() {
        use rattler_conda_types::compression_level::CompressionLevel;

        let staging = tempfile::tempdir().unwrap();
        let base = staging.path();
        let info = base.join("info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(
            info.join("index.json"),
            r#"{"name":"reviewconda","version":"1.0.0","build":"h0"}"#,
        )
        .unwrap();
        std::fs::write(
            info.join("paths.json"),
            r#"{"paths_version":1,"paths":[{"_path":"bin/reviewcmd","path_type":"hardlink"}]}"#,
        )
        .unwrap();
        let paths = vec![info.join("index.json"), info.join("paths.json")];
        let mut bytes = std::io::Cursor::new(Vec::new());
        rattler_package_streaming::write::write_conda_package(
            &mut bytes,
            base,
            &paths,
            CompressionLevel::Default,
            None,
            "reviewconda-1.0.0-h0",
            None,
            None,
        )
        .unwrap();
        let archive = base.join("reviewconda-1.0.0-h0.conda");
        std::fs::write(&archive, bytes.into_inner()).unwrap();

        assert_eq!(
            read_archive_package_paths(&archive),
            vec!["bin/reviewcmd".to_string()]
        );
    }

    /// The legacy reinstall path end to end: an old install recorded only the
    /// main package's paths, so every command in the shared prefix is withheld;
    /// after a reinstall writes the merged record, the direct components'
    /// commands become owned and the shim predicate enables them.
    ///
    /// This drives `finalize_conda_install`, which is what turns the record into
    /// the manifest the shim layer reads. Comparing path arrays alone would not
    /// show that the two records produce different published sets.
    #[cfg(feature = "install")]
    #[test]
    fn a_legacy_main_only_record_withholds_components_until_a_reinstall_merges_them() {
        use rattler_conda_types::{PackageName, PackageRecord, RepoDataRecord, Version};
        use std::str::FromStr as _;

        let temporary = tempfile::tempdir().unwrap();
        let ctx = test_ctx(temporary.path());
        let mut package = PackageRecord::new(
            PackageName::from_str("mysql").unwrap(),
            Version::from_str("8.0.33").unwrap(),
            "h0".to_string(),
        );
        package.depends = vec![
            "mysql-server >=8.0.33".to_string(),
            "mysql-client >=8.0.33".to_string(),
        ];
        package.sha256 = Some([3u8; 32].into());
        let record = RepoDataRecord {
            package_record: package,
            identifier: rattler_conda_types::package::DistArchiveIdentifier::from_str(
                "mysql-8.0.33-h0.conda",
            )
            .unwrap(),
            url: url::Url::parse(
                "https://conda.anaconda.org/conda-forge/linux-64/mysql-8.0.33-h0.conda",
            )
            .unwrap(),
            channel: None,
        };
        let tv = ToolVersion::new("conda:mysql", "8.0.33");
        let locator = conda_install_locator(&ctx, "conda:mysql", &tv, &[record]).unwrap();
        let root = locator.install_root().to_path_buf();
        std::fs::create_dir_all(&root).unwrap();

        // The commands the components installed into the shared prefix.
        for name in ["mysql", "mysqladmin", "mysqld"] {
            let relative = command_path(name);
            let path = root.join(&relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        // An install from before the component rule captured only the requested
        // package's own files. For `mysql` those are non-bin paths, so the
        // record is non-empty while naming no command -- the legacy state.
        write_owned_paths(
            &root,
            &Ownership::Known(vec![
                "share/doc/mysql/README".to_string(),
                "share/man/man1/mysql.1".to_string(),
            ]),
        )
        .unwrap();
        assert_eq!(
            owned_bin_names(&root),
            Some(Vec::new()),
            "the legacy record names no command"
        );

        finalize_conda_install(&locator).unwrap();
        assert!(root.join(".osdk-complete").is_file());
        let before = DynamicToolManifest::load(&root).unwrap();
        assert_eq!(before.bins.len(), 3);
        for bin in &before.bins {
            assert!(
                !bin.owned,
                "the legacy manifest withholds `{}` because the record never named it",
                bin.name
            );
        }
        // The legacy prefix through the real shim layer: nothing is generated
        // or routed even though the commands exist on disk.
        let settings = crate::config::ShimSettings::default();
        let (legacy_generated, legacy_owners) = shim_layer(&ctx, &before, "conda:mysql", &settings);
        assert!(
            legacy_generated.is_empty(),
            "the legacy manifest publishes nothing: {legacy_generated:?}"
        );
        assert!(
            legacy_owners.is_empty(),
            "the legacy manifest routes nothing: {legacy_owners:?}"
        );

        // A forced reinstall captures the direct components too and merges their
        // commands into the same record.
        write_owned_paths(
            &root,
            &Ownership::Known(vec![
                "share/doc/mysql/README".to_string(),
                "share/man/man1/mysql.1".to_string(),
                command_path("mysql"),
                command_path("mysqladmin"),
                command_path("mysqld"),
            ]),
        )
        .unwrap();
        assert_eq!(
            owned_bin_names(&root),
            Some(vec![
                "mysql".to_string(),
                "mysqladmin".to_string(),
                "mysqld".to_string()
            ]),
            "the merged record names the component commands"
        );

        finalize_conda_install(&locator).unwrap();
        assert!(root.join(".osdk-complete").is_file());
        let after = DynamicToolManifest::load(&root).unwrap();
        let owned: BTreeMap<&str, bool> = after
            .bins
            .iter()
            .map(|bin| (bin.name.as_str(), bin.owned))
            .collect();
        let settings = crate::config::ShimSettings::default();
        for name in ["mysql", "mysqladmin", "mysqld"] {
            assert_eq!(owned.get(name), Some(&true), "`{name}` must become owned");
            assert!(
                crate::shim::shim_is_enabled_for(&settings, "conda:mysql", name, true),
                "`{name}` must be enabled once it is owned"
            );
        }
        // The same prefix through the shim layer now generates and routes all
        // three, and `exclude` reclaims one.
        let (generated, owners) = shim_layer(&ctx, &after, "conda:mysql", &settings);
        assert_eq!(
            generated,
            vec![
                "mysql".to_string(),
                "mysqladmin".to_string(),
                "mysqld".to_string()
            ]
        );
        for name in ["mysql", "mysqladmin", "mysqld"] {
            assert_eq!(
                owners
                    .get(name)
                    .and_then(|candidates| candidates.first())
                    .map(|candidate| candidate.absolute_path()),
                Some(root.join(command_path(name))),
                "`{name}` routes to the reinstalled prefix"
            );
        }
        let excluded = crate::config::ShimSettings {
            exclude: vec!["mysqladmin".to_string()],
            ..Default::default()
        };
        assert!(crate::shim::remove_managed_shim(&ctx.dirs, "mysqladmin").unwrap());
        let (excluded_generated, _) = shim_layer(&ctx, &after, "conda:mysql", &excluded);
        assert_eq!(
            excluded_generated,
            vec!["mysql".to_string(), "mysqld".to_string()]
        );
        assert!(!ctx.dirs.shims().join("mysqladmin").exists());
    }

    /// The ownership-empty warning names a command the user asked for, not an
    /// unrelated closure tool. `conda:mysql`'s withheld set starts with
    /// `c_rehash`, an OpenSSL helper; the `mysql*` commands are the useful
    /// example. See docs/bugs/006.
    #[test]
    fn the_empty_ownership_warning_names_a_related_command() {
        let temporary = tempfile::tempdir().unwrap();
        let prefix = temporary.path();
        let identity = InstallIdentity::new(
            "conda:mysql",
            "8.0.33",
            "linux-64",
            InstallScope::Isolated,
            &BTreeMap::new(),
            Vec::new(),
            BTreeMap::from([("artifact-file".to_string(), "mysql.conda".to_string())]),
        )
        .unwrap();
        let mut manifest = DynamicToolManifest::from_identity(identity).unwrap();
        for name in ["c_rehash", "mysql", "mysqladmin", "mysqld"] {
            manifest.bins.push(DynamicToolBin {
                name: name.to_string(),
                path: format!("bin/{name}"),
                owned: false,
            });
        }
        manifest.write_atomic(prefix).unwrap();

        assert_eq!(withheld_example(prefix, "mysql"), Some("mysql".to_string()));
        // No related name: the caller keeps its placeholder rather than
        // offering `c_rehash`.
        assert_eq!(withheld_example(prefix, "clang"), None);
    }

    /// The empty-ownership warning must point at the layer that selected the
    /// tool: a global selection needs `-g`, or the hint writes into a project
    /// config and stops working outside that project. `where -g` is npm-only,
    /// so the warning reads the merged entry's provenance. See docs/bugs/008.
    #[test]
    fn the_empty_ownership_hint_follows_the_selecting_scope() {
        let temporary = tempfile::tempdir().unwrap();
        let user = temporary.path().join("config.toml");
        std::fs::write(&user, "[tools]\n\"conda:m2-base\" = \"2022.6.1\"\n").unwrap();
        let global = crate::config::Config::load(&user, temporary.path()).unwrap();
        assert_eq!(
            expose_command_hint(&global, "conda:m2-base", "make"),
            "osdk config set -g shims.conda:m2-base.expose \"make\""
        );

        let project = temporary.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("osdk.toml"),
            "[tools]\n\"conda:m2-base\" = \"2022.6.1\"\n",
        )
        .unwrap();
        let scoped = crate::config::Config::load(&user, &project).unwrap();
        assert_eq!(
            expose_command_hint(&scoped, "conda:m2-base", "make"),
            "osdk config set shims.conda:m2-base.expose \"make\""
        );
    }

    /// Recorded paths are normalized when captured, so a record written on one
    /// platform is readable on the other.
    #[cfg(feature = "install")]
    #[test]
    fn recorded_paths_are_normalized_to_forward_slashes() {
        let content = br#"{"paths":[{"_path":"Library\\bin\\mysql.exe"},{"_path":"bin/mysql"}]}"#;
        assert_eq!(
            parse_package_paths(content),
            vec!["Library/bin/mysql.exe".to_string(), "bin/mysql".to_string()]
        );
    }

    /// The published-command safety boundary is unchanged for family commands:
    /// a symlink that resolves outside the prefix is refused, and the failed
    /// install root is removed.
    #[cfg(feature = "install")]
    #[test]
    fn a_published_command_that_escapes_the_prefix_is_refused() {
        use rattler_conda_types::{PackageName, PackageRecord, RepoDataRecord, Version};
        use std::str::FromStr as _;

        let temporary = tempfile::tempdir().unwrap();
        let ctx = test_ctx(temporary.path());
        let mut package = PackageRecord::new(
            PackageName::from_str("mysql").unwrap(),
            Version::from_str("8.0.33").unwrap(),
            "h0".to_string(),
        );
        package.depends = vec!["mysql-server >=8.0.33".to_string()];
        package.sha256 = Some([1u8; 32].into());
        let record = RepoDataRecord {
            package_record: package,
            identifier: rattler_conda_types::package::DistArchiveIdentifier::from_str(
                "mysql-8.0.33-h0.conda",
            )
            .unwrap(),
            url: url::Url::parse(
                "https://conda.anaconda.org/conda-forge/linux-64/mysql-8.0.33-h0.conda",
            )
            .unwrap(),
            channel: None,
        };
        let tv = ToolVersion::new("conda:mysql", "8.0.33");
        let locator = conda_install_locator(&ctx, "conda:mysql", &tv, &[record]).unwrap();
        let root = locator.install_root().to_path_buf();
        std::fs::create_dir_all(&root).unwrap();

        let outside = temporary.path().join("outside-mysqld");
        std::fs::write(&outside, b"payload").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let bin = if cfg!(windows) {
            root.join("Library").join("bin")
        } else {
            root.join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();
        let file = if cfg!(windows) {
            "mysqld.exe"
        } else {
            "mysqld"
        };
        let link = bin.join(file);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&outside, &link).is_err() {
            // Unprivileged Windows cannot create symlinks; the escape check
            // itself is platform-independent.
            return;
        }

        write_owned_paths(
            &root,
            &Ownership::Known(vec![format!("{}/{file}", test_bin_prefix())]),
        )
        .unwrap();

        let error = finalize_conda_install(&locator).unwrap_err();
        assert!(error.to_string().contains("resolves outside"), "{error}");
        assert!(!root.exists(), "a failed finalize must remove the root");
    }

    /// A channel is a remote party. The archive name becomes a path under the
    /// scratch dir, so a record that names itself `../../evil` must be refused
    /// rather than allowed to write outside it -- including when the separator
    /// arrives percent-encoded.
    #[test]
    fn archive_names_that_could_escape_the_download_dir_are_refused() {
        let ok = |raw: &str| archive_file_name(&url::Url::parse(raw).unwrap());

        assert_eq!(
            ok("https://conda.anaconda.org/conda-forge/win-64/clang-23.1.1-h1.conda").as_deref(),
            Some("clang-23.1.1-h1.conda")
        );
        assert_eq!(
            ok("https://conda.anaconda.org/conda-forge/linux-64/x-1.tar.bz2").as_deref(),
            Some("x-1.tar.bz2")
        );

        for hostile in [
            // Trailing slash: no file component at all.
            "https://conda.anaconda.org/conda-forge/win-64/",
            // Percent-encoded separators must not survive decoding.
            "https://conda.anaconda.org/c/%2E%2E%2Fevil",
            "https://conda.anaconda.org/c/%2Fetc%2Fpasswd",
            "https://conda.anaconda.org/c/a%5Cb",
            // A bare dot-dot segment.
            "https://conda.anaconda.org/c/..",
        ] {
            assert!(
                ok(hostile).is_none(),
                "`{hostile}` should not yield a usable file name"
            );
        }
    }

    /// The whole point of preferring upstream: only it serves shards. Getting
    /// this wrong costs 445.9 MB and 27.6 s instead of 1.6 MB and 1.8 s.
    #[test]
    fn only_upstream_is_known_to_serve_sharded_repodata() {
        assert!(serves_sharded_repodata(UPSTREAM_BASE));
        assert!(serves_sharded_repodata("https://conda.anaconda.org/"));
        for mirror in MIRRORS {
            assert!(
                !serves_sharded_repodata(mirror.1),
                "{} does not serve shards and must not be treated as if it did",
                mirror.0
            );
        }
    }

    /// Mirrors must rank behind upstream. `Source::official` uses priority 0
    /// and lower wins, so a mirror with a *smaller* number would quietly
    /// become the metadata source and drag in whole-subdir repodata.
    #[test]
    fn explicit_source_reuse_requires_matching_conda_channels() {
        let temp = tempfile::tempdir().unwrap();
        let source = Source::official("anaconda", UPSTREAM_BASE);
        assert!(!conda_channel_receipt_matches(temp.path(), &source));
        for (channels, expected) in [
            (vec![format!("{UPSTREAM_BASE}/conda-forge/")], true),
            (vec![format!("{UPSTREAM_BASE}.evil/conda-forge/")], false),
            (
                vec![
                    format!("{UPSTREAM_BASE}/conda-forge/"),
                    "https://private.example.test/channel/".into(),
                ],
                false,
            ),
        ] {
            std::fs::write(
                temp.path().join(CHANNEL_RECEIPT),
                serde_json::to_vec(&channels).unwrap(),
            )
            .unwrap();
            assert_eq!(
                conda_channel_receipt_matches(temp.path(), &source),
                expected
            );
        }
    }

    #[test]
    fn mirrors_rank_behind_upstream() {
        let backend = CondaBackend::from_id("conda:ruff").unwrap();
        let sources = backend.default_sources();
        let official = sources
            .iter()
            .find(|source| source.kind == crate::source::SourceKind::Official)
            .expect("an upstream source");
        assert_eq!(official.download_url, UPSTREAM_BASE);
        for source in sources
            .iter()
            .filter(|source| source.kind == crate::source::SourceKind::Mirror)
        {
            assert!(
                source.priority > official.priority,
                "{} must not outrank upstream",
                source.id
            );
        }
    }
}
