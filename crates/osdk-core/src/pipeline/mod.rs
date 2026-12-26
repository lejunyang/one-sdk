//! Install pipeline orchestrator: download → verify → extract → CAS ingest →
//! materialize. Shared by all archive-based backends (node/go/python/java,
//! standalone pnpm/yarn).

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dirs::{create_dir_all, Dirs, InstallLocator};
use crate::error::{Error, Result};
use crate::lock::FileLock;
use crate::store::link::LinkMode;
use crate::store::manifest::Manifest;
use crate::store::Cas;
use crate::verification::{GithubAttestation, VerificationEvidence};
use crate::version::ToolVersion;

pub mod download;
pub mod extract;
mod receipt;
mod reinstall;
pub use reinstall::reinstall_fixed;
pub mod verify;
use receipt::merge_artifact_evidence;
pub use receipt::{checked_artifact_receipt, checked_artifact_receipt_at, InstallRecord};

pub use extract::ArchiveKind;
pub use verify::HashAlgo;

/// Everything a backend must supply to install one version via the pipeline.
pub struct InstallPlan {
    pub tool: String,
    pub version: String,
    /// Candidate archive URLs, best-first. The pipeline tries each until one
    /// downloads successfully (source failover).
    pub urls: Vec<String>,
    /// Filename to save the archive as (used for kind detection + naming).
    pub file_name: String,
    pub kind: ArchiveKind,
    /// Optional expected checksum for the archive.
    pub checksum: Option<Checksum>,
    /// Whether to strip a single top-level directory during extraction.
    pub strip_root: bool,
    /// Optional safe relative subdirectory to materialize after extraction.
    pub subdir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksum {
    pub algo: HashAlgo,
    pub hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactReceipt {
    pub url: String,
    pub file_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<VerificationEvidence>,
}

pub const ARTIFACT_RECEIPT_FILE: &str = ".osdk-artifact.json";
const ARTIFACT_RECEIPT_MAX_BYTES: u64 = 64 * 1024;
pub const LOCKED_ARTIFACT_URL_OPTION: &str = "__osdk_artifact_url";
pub const LOCKED_ARTIFACT_FILE_OPTION: &str = "__osdk_artifact_file";
pub const LOCKED_ARTIFACT_CHECKSUM_OPTION: &str = "__osdk_artifact_checksum";
pub const LOCKED_ARTIFACT_SUBDIR_OPTION: &str = "__osdk_artifact_subdir";

/// Context passed into the pipeline run.
pub struct PipelineCtx<'a> {
    pub client: &'a reqwest::Client,
    pub dirs: &'a Dirs,
    pub cas: &'a Cas,
    pub link_mode: LinkMode,
    pub show_progress: bool,
    pub offline: bool,
    pub require_checksums: bool,
}

struct ArtifactVerification {
    evidence: Vec<VerificationEvidence>,
    authenticated_checksum: Option<Checksum>,
}

struct ArtifactVerifier<'a> {
    client: &'a reqwest::Client,
    dirs: &'a Dirs,
    offline: bool,
    require_checksums: bool,
    attestation: Option<&'a GithubAttestation>,
}

async fn verify_artifact(
    path: &Path,
    display_name: &str,
    expected_checksum: Option<&Checksum>,
    verifier: &ArtifactVerifier<'_>,
) -> Result<ArtifactVerification> {
    if let Some(checksum) = expected_checksum {
        verify::verify_file(path, &checksum.hex, checksum.algo, display_name)?;
    }

    let evidence = if let Some(attestation) = verifier.attestation {
        crate::verification::verify_github_attestation(
            verifier.client,
            verifier.dirs,
            verifier.offline,
            path,
            attestation,
        )
        .await?
        .into_iter()
        .collect()
    } else {
        Vec::new()
    };
    let authenticated_checksum = evidence
        .first()
        .map(|item| parse_checksum(item.digest()))
        .transpose()?;
    if verifier.require_checksums && expected_checksum.is_none() && authenticated_checksum.is_none()
    {
        return Err(Error::other(format!(
            "checksum required but unavailable for {display_name}"
        )));
    }

    Ok(ArtifactVerification {
        evidence,
        authenticated_checksum,
    })
}

pub fn locked_install_plan(
    tool: &str,
    version: &ToolVersion,
    strip_root: bool,
) -> Result<Option<InstallPlan>> {
    let Some(artifact) = locked_artifact(version)? else {
        return Ok(None);
    };
    Ok(Some(InstallPlan {
        tool: tool.to_string(),
        version: version.version.clone(),
        urls: vec![artifact.url],
        kind: ArchiveKind::from_name(&artifact.file_name)?,
        file_name: artifact.file_name,
        checksum: artifact
            .checksum
            .as_deref()
            .map(parse_checksum)
            .transpose()?,
        strip_root,
        subdir: version
            .options
            .get(LOCKED_ARTIFACT_SUBDIR_OPTION)
            .map(PathBuf::from),
    }))
}

pub fn locked_artifact(version: &ToolVersion) -> Result<Option<ArtifactReceipt>> {
    let Some(url) = version.options.get(LOCKED_ARTIFACT_URL_OPTION) else {
        return Ok(None);
    };
    let file_name = version
        .options
        .get(LOCKED_ARTIFACT_FILE_OPTION)
        .ok_or_else(|| Error::other("locked artifact is missing its file name"))?
        .clone();
    Ok(Some(ArtifactReceipt {
        url: url.clone(),
        file_name,
        checksum: version
            .options
            .get(LOCKED_ARTIFACT_CHECKSUM_OPTION)
            .cloned(),
        evidence: Vec::new(),
    }))
}

/// Marker file written at the install root once an install is complete.
const COMPLETE_MARKER: &str = ".osdk-complete";

/// Some backends derive the filename from the end of a URL. Never display
/// signed queries or fragments, and keep control characters out of logs.
/// Use the original name for cache keys, verification and receipts.
pub(crate) fn diagnostic_filename(value: &str) -> String {
    let name = value.split(['?', '#']).next().unwrap_or_default();
    if name.is_empty() {
        return "[redacted]".into();
    }
    name.escape_debug().to_string()
}

/// Identify the local artifact, never the candidate URL or its credentials.
pub(crate) fn offline_artifact_cache_miss(name: impl std::fmt::Display) -> Error {
    Error::other(crate::t!("err.offline_artifact_cache_miss", name = name))
}

/// Run the full pipeline for one plan. Returns the install directory.
pub async fn run(plan: &InstallPlan, ctx: &PipelineCtx<'_>) -> Result<PathBuf> {
    run_with_attestation(plan, ctx, None).await
}

pub async fn run_with_attestation(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    attestation: Option<&GithubAttestation>,
) -> Result<PathBuf> {
    run_with_attestation_inner_at(plan, ctx, attestation, None, None).await
}

/// Materialize an archive and write its receipt at an identity-qualified root,
/// leaving the completion marker to the dynamic backend finalizer.
pub(crate) async fn run_with_attestation_unfinalized_at(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    attestation: Option<&GithubAttestation>,
    locator: &InstallLocator,
) -> Result<PathBuf> {
    run_with_attestation_inner_at(plan, ctx, attestation, Some(locator), None).await
}

type FinalizeFiles<'a> = &'a (dyn Fn(&Path, &mut Manifest) -> Result<()> + Sync);

/// Generate backend-owned files under the fixed install lock, only on a
/// fresh materialization and before publishing the receipt and marker.
#[cfg(feature = "install")]
pub(crate) async fn run_with_finalizer(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    finalize: impl Fn(&Path, &mut Manifest) -> Result<()> + Send + Sync,
) -> Result<PathBuf> {
    run_with_attestation_inner_at(plan, ctx, None, None, Some(&finalize)).await
}

async fn run_with_attestation_inner_at(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    attestation: Option<&GithubAttestation>,
    locator: Option<&InstallLocator>,
    finalize: Option<FinalizeFiles<'_>>,
) -> Result<PathBuf> {
    let install_dir = locator
        .map(|locator| locator.install_root().to_path_buf())
        .unwrap_or_else(|| ctx.dirs.install_path(&plan.tool, &plan.version));
    let archive_path = match locator {
        Some(locator) => artifact_cache_path_for_locator(ctx.dirs, locator, &plan.file_name)?,
        None => artifact_cache_path(ctx.dirs, &plan.tool, &plan.version, &plan.file_name)?,
    };
    let _cache_lease = crate::cache::downloads::Lease::acquire(ctx.dirs)?;
    crate::cache::downloads::record(ctx.dirs, &archive_path, false)?;

    // Fixed backends acquire the traditional tool/version lock here. Dynamic
    // callers hold their locator lock across backend-specific post-processing
    // and manifest publication, so reacquiring it here would self-deadlock.
    let version_lock = if locator.is_none() {
        Some(FileLock::acquire(install_lock_path(
            ctx.dirs,
            &plan.tool,
            &plan.version,
        ))?)
    } else {
        None
    };

    let forced = locator.is_none() && reinstall::requested(&install_dir);
    if forced {
        reinstall::check_target(&install_dir)?;
    }
    let complete = install_dir.join(COMPLETE_MARKER).exists();
    // Idempotency: already installed and marked complete.
    if complete && !forced {
        if let Some(attestation) = attestation {
            let evidence = crate::verification::verify_github_attestation(
                ctx.client,
                ctx.dirs,
                ctx.offline,
                &archive_path,
                attestation,
            )
            .await?;
            merge_artifact_evidence(&install_dir, evidence)?;
        }
        return Ok(install_dir);
    }
    // Stale/partial dir from a previous failed run: clean it.
    if !complete && install_dir.exists() {
        let _ = std::fs::remove_dir_all(&install_dir);
    }

    // 1. Acquire a complete, verified, extractable candidate. A source is not
    // usable merely because its probe and HTTP request succeeded: mirrors can
    // lag, serve an error page with status 200, or contain a corrupt artifact.
    let label = format!("{}@{}", plan.tool, plan.version);
    let cached = archive_path.exists();
    if ctx.offline && !cached {
        return Err(offline_artifact_cache_miss(format_args!(
            "{label} ({})",
            diagnostic_filename(&plan.file_name)
        )));
    }
    // A checksum discovered during an earlier online install remains the
    // integrity contract for an offline reinstall and for later source retries,
    // even when checksum discovery itself requires the network.
    let persisted_checksum = if plan.checksum.is_none() {
        read_cached_checksum(&archive_path)
    } else {
        None
    };
    let verified_checksum = plan.checksum.as_ref().or(persisted_checksum.as_ref());
    let scratch = locator
        .map(|locator| locator.scratch_root().join(std::process::id().to_string()))
        .unwrap_or_else(|| scratch_path(ctx.dirs, &plan.tool, &plan.version));

    let cached_url = read_cached_source_url(&archive_path)
        .or_else(|| plan.urls.first().cloned())
        .unwrap_or_default();
    let mut selected: Option<(String, ArtifactVerification)> = None;
    let mut last_err: Option<Error> = None;

    if cached {
        match prepare_archive_candidate(
            plan,
            ctx,
            attestation,
            &archive_path,
            &scratch,
            verified_checksum,
            locator.is_some(),
        )
        .await
        {
            Ok(verification) => selected = Some((cached_url, verification)),
            Err(error) if ctx.offline => return Err(error),
            Err(error) => {
                tracing::warn!(
                    tool = %label,
                    file = %diagnostic_filename(&plan.file_name),
                    error = %error,
                    "cached artifact failed validation; retrying candidate sources"
                );
                discard_cached_artifact(&archive_path);
                let _ = std::fs::remove_dir_all(&scratch);
                last_err = Some(error);
            }
        }
    }

    if selected.is_none() {
        for (index, url) in plan.urls.iter().enumerate() {
            discard_cached_artifact(&archive_path);
            let result = async {
                download::download(ctx.client, url, &archive_path, &label, ctx.show_progress)
                    .await?;
                prepare_archive_candidate(
                    plan,
                    ctx,
                    attestation,
                    &archive_path,
                    &scratch,
                    verified_checksum,
                    locator.is_some(),
                )
                .await
            }
            .await;
            match result {
                Ok(verification) => {
                    selected = Some((url.clone(), verification));
                    break;
                }
                Err(error) => {
                    tracing::warn!(
                        file = %diagnostic_filename(&plan.file_name),
                        attempt = index + 1,
                        total = plan.urls.len(),
                        "{}",
                        crate::i18n::trf(
                            "log.download_failover",
                            &[("err", &error.to_string())]
                        )
                    );
                    discard_cached_artifact(&archive_path);
                    let _ = std::fs::remove_dir_all(&scratch);
                    last_err = Some(error);
                }
            }
        }
    }

    let (selected_url, verification) = selected.ok_or_else(|| {
        last_err.unwrap_or_else(|| Error::NoUsableSource {
            tool: plan.tool.clone(),
            tried: plan.urls.len(),
        })
    })?;
    write_cached_source_url(&archive_path, &selected_url);
    if let Some(checksum) = verified_checksum {
        write_cached_checksum(&archive_path, checksum);
        tracing::info!(file = %diagnostic_filename(&plan.file_name), "{}", crate::i18n::tr("log.checksum_verified"));
    } else if let Some(checksum) = verification.authenticated_checksum.as_ref() {
        write_cached_checksum(&archive_path, checksum);
    } else {
        tracing::debug!(file = %diagnostic_filename(&plan.file_name), "no checksum available; skipping verification");
    }

    let materialize_root = match plan.subdir.as_deref() {
        Some(subdir) => safe_subdir(&scratch, subdir)?,
        None => scratch.clone(),
    };

    // 2. Ingest into CAS + materialize into the install dir.
    let report = if forced && complete {
        let stage = reinstall::stage(&install_dir)?;
        let report = ctx.cas.ingest_tree(
            &materialize_root,
            &stage.path().join("next"),
            &plan.tool,
            &plan.version,
            ctx.link_mode,
        )?;
        reinstall::publish(
            &install_dir,
            stage,
            version_lock.expect("fixed install lock"),
            ctx.cas,
        )?;
        report
    } else {
        ctx.cas.ingest_tree(
            &materialize_root,
            &install_dir,
            &plan.tool,
            &plan.version,
            ctx.link_mode,
        )?
    };
    let _ = std::fs::remove_dir_all(&scratch);

    // 3. Finalize.
    let receipt = ArtifactReceipt {
        url: selected_url,
        file_name: plan.file_name.clone(),
        checksum: verified_checksum.map(format_checksum).or_else(|| {
            verification
                .authenticated_checksum
                .as_ref()
                .map(format_checksum)
        }),
        evidence: verification.evidence,
    };
    if locator.is_none() {
        let mut manifest = report.manifest;
        if let Some(finalize) = finalize {
            if let Err(error) = finalize(&install_dir, &mut manifest) {
                let _ = std::fs::remove_dir_all(&install_dir);
                return Err(error);
            }
        }
        receipt::publish(&install_dir, manifest, &receipt)?;
        if !(forced && complete) {
            std::fs::write(install_dir.join(COMPLETE_MARKER), b"")
                .map_err(|e| Error::io(install_dir.join(COMPLETE_MARKER), e))?;
        }
    } else {
        write_artifact_receipt(&install_dir, &receipt)?;
    }

    tracing::debug!(
        tool = %plan.tool,
        version = %plan.version,
        files = report.files_written,
        new_objects = report.objects_new,
        "install materialized"
    );

    Ok(install_dir)
}

async fn prepare_archive_candidate(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    attestation: Option<&GithubAttestation>,
    archive_path: &Path,
    scratch: &Path,
    expected_checksum: Option<&Checksum>,
    dynamic: bool,
) -> Result<ArtifactVerification> {
    let name = format!(
        "{}@{} ({})",
        plan.tool,
        plan.version,
        diagnostic_filename(&plan.file_name)
    );
    let verification = verify_artifact(
        archive_path,
        &name,
        expected_checksum,
        &ArtifactVerifier {
            client: ctx.client,
            dirs: ctx.dirs,
            offline: ctx.offline,
            require_checksums: ctx.require_checksums,
            attestation,
        },
    )
    .await?;
    if scratch.exists() {
        let _ = std::fs::remove_dir_all(scratch);
    }
    create_dir_all(scratch)?;
    if let Err(error) = extract::extract(archive_path, scratch, plan.kind, plan.strip_root) {
        if !ctx.offline {
            return Err(error);
        }
        // A replacement must have the same verified digest. Fetching those
        // same bytes again would not resolve an extraction failure.
        let can_refresh = !plan.urls.is_empty()
            && expected_checksum.is_none()
            && verification.authenticated_checksum.is_none();
        return Err(offline_extraction_error(error, &name, can_refresh));
    }
    let root = match plan.subdir.as_deref() {
        Some(subdir) => safe_subdir(scratch, subdir)?,
        None => scratch.to_path_buf(),
    };
    // A conflicting archive cannot be materialized. Reject it before
    // publishing cache metadata so a usable mirror can still be selected.
    receipt::check_root(&root, dynamic)?;
    Ok(verification)
}

fn offline_extraction_error(error: Error, name: &str, can_refresh: bool) -> Error {
    // Keep the failing path, I/O kind and original cause available to callers.
    #[derive(Debug, thiserror::Error)]
    #[error("{source}\n{hint}")]
    struct ExtractionFailure {
        source: std::io::Error,
        hint: String,
    }

    let hint = if can_refresh {
        crate::t!("err.offline_archive_retry", name = name)
    } else {
        crate::t!("err.offline_archive_check", name = name)
    };
    match error {
        Error::Io { path, source } => Error::io(
            path,
            std::io::Error::new(source.kind(), ExtractionFailure { source, hint }),
        ),
        Error::Other(message) => Error::other(format!("{message}\n{hint}")),
        other => other,
    }
}

fn discard_cached_artifact(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(source_url_cache_path(path));
}

fn scratch_path(dirs: &Dirs, tool: &str, version: &str) -> PathBuf {
    dirs.tmp()
        .join(crate::dirs::sanitize_tool_id(tool))
        .join(format!(
            "{}-{}",
            crate::dirs::sanitize_version_component(version),
            std::process::id()
        ))
}

fn install_lock_path(dirs: &Dirs, tool: &str, version: &str) -> PathBuf {
    dirs.lock_dir(tool).join(format!(
        "{}.lock",
        crate::dirs::sanitize_version_component(version)
    ))
}

fn safe_subdir(root: &std::path::Path, subdir: &std::path::Path) -> Result<PathBuf> {
    if subdir.is_absolute()
        || subdir
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(Error::config(format!(
            "unsafe archive subdirectory `{}`",
            subdir.display()
        )));
    }
    let selected = root.join(subdir);
    if !selected.is_dir() {
        return Err(Error::other(format!(
            "archive subdirectory does not exist: {}",
            subdir.display()
        )));
    }
    Ok(selected)
}

/// Whether a tool@version is installed (complete marker present).
/// Drop the completion marker so the next install rebuilds the directory.
///
/// Every install path treats the marker as proof that the contents are already
/// correct, and none of them look at the bytes, so a reinstall over an install
/// whose files changed after the fact would otherwise return immediately and
/// report success without repairing anything. Removing the marker is what makes
/// the existing "stale dir, clean it" path take over.
///
/// Leaves the directory in place: the pipeline removes it once it gets past the
/// marker check, and doing it here would throw the install away even if the
/// download that follows fails.
pub fn clear_complete_marker(dirs: &Dirs, tool: &str, version: &str) -> Result<()> {
    clear_complete_marker_at(&dirs.install_path(tool, version))
}

/// Invalidate only the resolved dynamic identity while holding its install lock.
/// Its parent is a version directory, not the directory containing the marker.
pub async fn clear_dynamic_complete_marker(
    dirs: &Dirs,
    identity: crate::tool::InstallIdentity,
) -> Result<()> {
    let locator = crate::dirs::InstallLocator::new(dirs, identity)?;
    tokio::task::spawn_blocking(move || {
        let _lock = crate::lock::FileLock::acquire(locator.lock_path())?;
        clear_complete_marker_at(locator.install_root())
    })
    .await
    .map_err(|error| Error::other(format!("dynamic reinstall preparation failed: {error}")))?
}

fn clear_complete_marker_at(root: &Path) -> Result<()> {
    let marker = root.join(COMPLETE_MARKER);
    match std::fs::remove_file(&marker) {
        Ok(()) => Ok(()),
        // Nothing installed, or already cleared: the caller's goal is met.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io(&marker, error)),
    }
}

/// Mark an install root complete.
///
/// Backends that materialize a tree themselves rather than unpacking a single
/// archive (conda solves a dependency closure into one prefix) never run the
/// pipeline, but `list_installed`, `is_installed` and the shim all key off this
/// marker. Exposing the writer keeps the marker's name owned by this module
/// instead of copied into each such backend.
///
/// Write this only once the install is otherwise finished: its presence is what
/// makes the version count as usable.
pub fn write_complete_marker(dirs: &Dirs, tool: &str, version: &str) -> Result<()> {
    let marker = dirs.install_path(tool, version).join(COMPLETE_MARKER);
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent).map_err(|error| Error::io(parent, error))?;
    }
    std::fs::write(&marker, b"").map_err(|error| Error::io(&marker, error))
}

pub fn is_installed(dirs: &Dirs, tool: &str, version: &str) -> bool {
    dirs.install_path(tool, version)
        .join(COMPLETE_MARKER)
        .exists()
}

/// Zip symlinks that an install extracted before osdk restored them, as
/// [`extract::zip_link_stubs`] finds them.
///
/// Empty when the install did not come from a zip, or when its archive is no
/// longer in the download cache: without the archive there is no way to tell a
/// stub from a file that really holds that text, and guessing would send every
/// old zip install into a reinstall.
pub fn zip_link_stubs_in(
    dirs: &Dirs,
    install_root: &Path,
    locator: Option<&InstallLocator>,
    tool: &str,
    version: &str,
) -> Result<Vec<String>> {
    let Some(receipt) = artifact_receipt_at(install_root) else {
        return Ok(Vec::new());
    };
    if !matches!(
        ArchiveKind::from_name(&receipt.file_name),
        Ok(ArchiveKind::Zip)
    ) {
        return Ok(Vec::new());
    }
    let archive = match locator {
        Some(locator) => artifact_cache_path_for_locator(dirs, locator, &receipt.file_name)?,
        None => artifact_cache_path(dirs, tool, version, &receipt.file_name)?,
    };
    if !archive.is_file() {
        return Ok(Vec::new());
    }
    extract::zip_link_stubs(install_root, &archive)
}

pub fn artifact_receipt(dirs: &Dirs, tool: &str, version: &str) -> Option<ArtifactReceipt> {
    artifact_receipt_at(&dirs.install_path(tool, version))
}

pub fn artifact_receipt_at(install_root: &Path) -> Option<ArtifactReceipt> {
    let bytes = crate::inventory::read_stable_regular_file(
        &install_root.join(ARTIFACT_RECEIPT_FILE),
        ARTIFACT_RECEIPT_MAX_BYTES,
    )
    .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Download a single executable into `<install>/bin/<exe_name>` and mark the
/// install complete. Tries each URL in order (failover), optionally verifying a
/// checksum. Used for standalone binaries (e.g. github: bare binaries).
#[allow(clippy::too_many_arguments)]
pub async fn install_single_binary(
    client: &reqwest::Client,
    dirs: &Dirs,
    tool: &str,
    version: &str,
    urls: &[String],
    exe_name: &str,
    download_name: &str,
    os: crate::platform::Os,
    checksum: Option<&Checksum>,
    show_progress: bool,
    offline: bool,
    require_checksums: bool,
    attestation: Option<&GithubAttestation>,
) -> Result<()> {
    install_single_binary_inner(
        client,
        dirs,
        tool,
        version,
        urls,
        exe_name,
        download_name,
        os,
        checksum,
        show_progress,
        offline,
        require_checksums,
        attestation,
        true,
    )
    .await
}

/// Install a bare executable and its receipt at an identity-qualified root
/// without publishing the completion marker.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn install_single_binary_unfinalized_at(
    client: &reqwest::Client,
    dirs: &Dirs,
    locator: &InstallLocator,
    urls: &[String],
    exe_name: &str,
    download_name: &str,
    os: crate::platform::Os,
    checksum: Option<&Checksum>,
    show_progress: bool,
    offline: bool,
    require_checksums: bool,
    attestation: Option<&GithubAttestation>,
) -> Result<()> {
    let identity = locator.identity();
    install_single_binary_inner_at(
        client,
        dirs,
        &identity.tool,
        &identity.version,
        urls,
        exe_name,
        download_name,
        os,
        checksum,
        show_progress,
        offline,
        require_checksums,
        attestation,
        false,
        Some(locator),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn install_single_binary_inner(
    client: &reqwest::Client,
    dirs: &Dirs,
    tool: &str,
    version: &str,
    urls: &[String],
    exe_name: &str,
    download_name: &str,
    os: crate::platform::Os,
    checksum: Option<&Checksum>,
    show_progress: bool,
    offline: bool,
    require_checksums: bool,
    attestation: Option<&GithubAttestation>,
    mark_complete: bool,
) -> Result<()> {
    install_single_binary_inner_at(
        client,
        dirs,
        tool,
        version,
        urls,
        exe_name,
        download_name,
        os,
        checksum,
        show_progress,
        offline,
        require_checksums,
        attestation,
        mark_complete,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn install_single_binary_inner_at(
    client: &reqwest::Client,
    dirs: &Dirs,
    tool: &str,
    version: &str,
    urls: &[String],
    exe_name: &str,
    download_name: &str,
    os: crate::platform::Os,
    checksum: Option<&Checksum>,
    show_progress: bool,
    offline: bool,
    require_checksums: bool,
    attestation: Option<&GithubAttestation>,
    mark_complete: bool,
    locator: Option<&InstallLocator>,
) -> Result<()> {
    let install_dir = locator
        .map(|locator| locator.install_root().to_path_buf())
        .unwrap_or_else(|| dirs.install_path(tool, version));
    validate_safe_filename("executable name", exe_name)?;
    let cached = match locator {
        Some(locator) => artifact_cache_path_for_locator(dirs, locator, download_name)?,
        None => artifact_cache_path(dirs, tool, version, download_name)?,
    };
    let _cache_lease = crate::cache::downloads::Lease::acquire(dirs)?;
    crate::cache::downloads::record(dirs, &cached, false)?;
    if install_dir.join(COMPLETE_MARKER).exists() {
        if let Some(attestation) = attestation {
            let evidence = crate::verification::verify_github_attestation(
                client,
                dirs,
                offline,
                &cached,
                attestation,
            )
            .await?;
            merge_artifact_evidence(&install_dir, evidence)?;
        }
        return Ok(());
    }
    if install_dir.exists() {
        let _ = std::fs::remove_dir_all(&install_dir);
    }
    let bin_dir = install_dir.join("bin");
    create_dir_all(&bin_dir)?;

    let file = diagnostic_filename(download_name);
    let name = format!("{tool}@{version} ({file})");
    if offline && !cached.exists() {
        return Err(offline_artifact_cache_miss(name));
    }
    let persisted_checksum = if checksum.is_none() {
        read_cached_checksum(&cached)
    } else {
        None
    };
    let verified_checksum = checksum.or(persisted_checksum.as_ref());

    let mut last_err: Option<Error> = None;
    let mut selected: Option<(String, ArtifactVerification)> = None;
    if offline {
        let url = read_cached_source_url(&cached)
            .or_else(|| urls.first().cloned())
            .unwrap_or_default();
        let verification = verify_artifact(
            &cached,
            &name,
            verified_checksum,
            &ArtifactVerifier {
                client,
                dirs,
                offline: true,
                require_checksums,
                attestation,
            },
        )
        .await?;
        selected = Some((url, verification));
    } else {
        // Bare binaries have no extraction step that can refresh the cache as a
        // side effect, so preserve the existing online behavior of fetching a
        // fresh candidate on every incomplete install.
        discard_cached_artifact(&cached);
        for (index, url) in urls.iter().enumerate() {
            discard_cached_artifact(&cached);
            let result = async {
                download::download(
                    client,
                    url,
                    &cached,
                    &format!("{tool}@{version}"),
                    show_progress,
                )
                .await?;
                verify_artifact(
                    &cached,
                    &name,
                    verified_checksum,
                    &ArtifactVerifier {
                        client,
                        dirs,
                        offline: false,
                        require_checksums,
                        attestation,
                    },
                )
                .await
            }
            .await;
            match result {
                Ok(verification) => {
                    selected = Some((url.clone(), verification));
                    break;
                }
                Err(error) => {
                    tracing::warn!(
                        url = %url,
                        attempt = index + 1,
                        total = urls.len(),
                        "{}",
                        crate::i18n::trf(
                            "log.binary_download_failed",
                            &[("err", &error.to_string())]
                        )
                    );
                    discard_cached_artifact(&cached);
                    last_err = Some(error);
                }
            }
        }
    }

    let (selected_url, verification) = selected.ok_or_else(|| {
        last_err.unwrap_or_else(|| Error::NoUsableSource {
            tool: tool.to_string(),
            tried: urls.len(),
        })
    })?;
    write_cached_source_url(&cached, &selected_url);
    if let Some(checksum) = verified_checksum {
        write_cached_checksum(&cached, checksum);
        tracing::info!(%file, "{}", crate::i18n::tr("log.checksum_verified"));
    } else if let Some(checksum) = verification.authenticated_checksum.as_ref() {
        write_cached_checksum(&cached, checksum);
    }

    let exe_suffix = os.exe_suffix();
    let dest = bin_dir.join(format!("{exe_name}{exe_suffix}"));
    std::fs::copy(&cached, &dest).map_err(|e| Error::io(&dest, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
    }

    write_artifact_receipt(
        &install_dir,
        &ArtifactReceipt {
            url: selected_url,
            file_name: download_name.to_string(),
            checksum: verified_checksum.map(format_checksum).or_else(|| {
                verification
                    .authenticated_checksum
                    .as_ref()
                    .map(format_checksum)
            }),
            evidence: verification.evidence,
        },
    )?;
    if mark_complete {
        std::fs::write(install_dir.join(COMPLETE_MARKER), b"")
            .map_err(|e| Error::io(install_dir.join(COMPLETE_MARKER), e))?;
    }
    Ok(())
}

/// Write the artifact receipt for an install root.
///
/// Backends that materialize a tree themselves never run the pipeline, but the
/// dynamic install contract requires this receipt beside the inventory
/// manifest. Exposing the writer keeps the receipt's filename and encoding
/// owned by this module rather than duplicated per backend.
pub fn write_artifact_receipt_at(
    install_dir: &std::path::Path,
    receipt: &ArtifactReceipt,
) -> Result<()> {
    write_artifact_receipt(install_dir, receipt)
}

fn write_artifact_receipt(install_dir: &std::path::Path, receipt: &ArtifactReceipt) -> Result<()> {
    let path = install_dir.join(ARTIFACT_RECEIPT_FILE);
    let bytes = serde_json::to_vec_pretty(receipt)?;
    std::fs::write(&path, bytes).map_err(|error| Error::io(path, error))
}

pub fn artifact_cache_path(
    dirs: &Dirs,
    tool: &str,
    version: &str,
    file_name: &str,
) -> Result<PathBuf> {
    validate_safe_filename("artifact file name", file_name)?;
    Ok(dirs
        .downloads()
        .join(crate::dirs::sanitize_tool_id(tool))
        .join(crate::dirs::sanitize_version_component(version))
        .join(file_name))
}

/// Cache path for an identity-qualified dynamic artifact. Keeping the install
/// fingerprint in this path prevents two material variants that happen to use
/// the same release filename from sharing unverified cached bytes.
pub(crate) fn artifact_cache_path_for_locator(
    dirs: &Dirs,
    locator: &InstallLocator,
    file_name: &str,
) -> Result<PathBuf> {
    validate_safe_filename("artifact file name", file_name)?;
    let identity = locator.identity();
    Ok(dirs
        .downloads()
        .join(crate::dirs::sanitize_tool_id(&identity.tool))
        .join(crate::dirs::sanitize_version_component(&identity.version))
        .join(crate::dirs::install_id_component(&identity.install_id)?)
        .join(file_name))
}

/// Seed or inspect the exact cache entry used by a dynamic install identity.
/// This is public for lock replay and integration fixtures; callers must still
/// verify the artifact before trusting cached bytes.
pub fn dynamic_artifact_cache_path(
    dirs: &Dirs,
    locator: &InstallLocator,
    file_name: &str,
) -> Result<PathBuf> {
    artifact_cache_path_for_locator(dirs, locator, file_name)
}

/// Reject filesystem-facing names that are not exactly one ordinary path
/// component on either Unix or Windows. Callers should reject rather than
/// sanitize these names because aliases could otherwise collide in the cache.
pub fn validate_safe_filename(label: &str, value: &str) -> Result<()> {
    let path = Path::new(value);
    if value.is_empty()
        || value.contains(['/', '\\', ':'])
        || path.components().count() != 1
        || !matches!(path.components().next(), Some(Component::Normal(_)))
    {
        return Err(Error::config(format!(
            "unsafe {label} `{}`",
            diagnostic_filename(value)
        )));
    }
    Ok(())
}

fn format_checksum(checksum: &Checksum) -> String {
    format!("{}:{}", checksum.algo.token(), checksum.hex)
}

pub fn parse_checksum(value: &str) -> Result<Checksum> {
    let (algorithm, hex) = value
        .split_once(':')
        .ok_or_else(|| Error::other(format!("invalid locked checksum `{value}`")))?;
    let algo = match algorithm {
        // Legacy digest, accepted only because some upstreams (Android SDK)
        // publish nothing stronger. Never emitted for other sources.
        "sha1" => HashAlgo::Sha1,
        "sha256" => HashAlgo::Sha256,
        "sha512" => HashAlgo::Sha512,
        "blake3" => HashAlgo::Blake3,
        _ => {
            return Err(Error::other(format!(
                "unsupported locked checksum `{algorithm}`"
            )));
        }
    };
    Ok(Checksum {
        algo,
        hex: hex.to_string(),
    })
}

fn checksum_cache_path(archive: &std::path::Path) -> PathBuf {
    let mut path = archive.as_os_str().to_os_string();
    path.push(".checksum");
    PathBuf::from(path)
}

fn source_url_cache_path(archive: &std::path::Path) -> PathBuf {
    let mut path = archive.as_os_str().to_os_string();
    path.push(".source-url");
    PathBuf::from(path)
}

fn write_cached_source_url(archive: &std::path::Path, url: &str) {
    let _ = std::fs::write(source_url_cache_path(archive), url);
}

fn read_cached_source_url(archive: &std::path::Path) -> Option<String> {
    let value = std::fs::read_to_string(source_url_cache_path(archive)).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn write_cached_checksum(archive: &std::path::Path, checksum: &Checksum) {
    let algorithm = checksum.algo.token();
    let _ = std::fs::write(
        checksum_cache_path(archive),
        format!("{algorithm} {}\n", checksum.hex),
    );
}

fn read_cached_checksum(archive: &std::path::Path) -> Option<Checksum> {
    let value = std::fs::read_to_string(checksum_cache_path(archive)).ok()?;
    let (algorithm, hex) = value.trim().split_once(' ')?;
    let algo = match algorithm {
        // Legacy digest, accepted only because some upstreams (Android SDK)
        // publish nothing stronger. Never emitted for other sources.
        "sha1" => HashAlgo::Sha1,
        "sha256" => HashAlgo::Sha256,
        "sha512" => HashAlgo::Sha512,
        "blake3" => HashAlgo::Blake3,
        _ => return None,
    };
    Some(Checksum {
        algo,
        hex: hex.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn tar_gz_bytes(contents: &[u8]) -> Vec<u8> {
        tar_gz_entry("package/bin/tool", contents)
    }

    fn tar_gz_entry(name: &str, contents: &[u8]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, name, contents).unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap()
    }

    fn serve_candidate_bodies(bodies: Vec<Vec<u8>>) -> (Vec<String>, std::thread::JoinHandle<()>) {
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

    fn test_dirs(temp: &tempfile::TempDir) -> Dirs {
        Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap()
    }

    #[test]
    fn receipt_read_never_waits_on_its_own_install_lock() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(&temp);
        let path = install_lock_path(&dirs, "fixture", "1");
        let read = || checked_artifact_receipt(&dirs, "fixture", "1");
        let publisher = FileLock::acquire(&path).unwrap();
        assert!(read().is_err());
        drop(publisher);
        assert_eq!(read().unwrap(), None);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(read().is_err());
    }

    #[tokio::test]
    async fn archive_falls_back_when_a_source_serves_the_wrong_checksum() {
        let good = tar_gz_bytes(b"verified");
        let temp = tempfile::tempdir().unwrap();
        let expected_path = temp.path().join("expected.tgz");
        std::fs::write(&expected_path, &good).unwrap();
        let checksum = verify::hash_file(&expected_path, HashAlgo::Sha256).unwrap();
        let (urls, server) = serve_candidate_bodies(vec![b"wrong bytes".to_vec(), good]);
        let successful_url = urls[1].clone();
        let dirs = test_dirs(&temp);
        dirs.ensure().unwrap();
        let cas = Cas::new(dirs.store.clone());
        let client = reqwest::Client::new();
        let plan = InstallPlan {
            tool: "checksum-fallback".into(),
            version: "1.0.0".into(),
            urls,
            file_name: "tool.tgz".into(),
            kind: ArchiveKind::TarGz,
            checksum: Some(Checksum {
                algo: HashAlgo::Sha256,
                hex: checksum,
            }),
            strip_root: true,
            subdir: None,
        };
        let ctx = PipelineCtx {
            client: &client,
            dirs: &dirs,
            cas: &cas,
            link_mode: LinkMode::Copy,
            show_progress: false,
            offline: false,
            require_checksums: true,
        };

        let install = run(&plan, &ctx).await.unwrap();
        server.join().unwrap();
        assert_eq!(
            std::fs::read(install.join("bin/tool")).unwrap(),
            b"verified"
        );
        assert_eq!(
            artifact_receipt(&dirs, "checksum-fallback", "1.0.0")
                .unwrap()
                .url,
            successful_url
        );
    }

    #[tokio::test]
    async fn archive_falls_back_when_a_source_serves_an_invalid_archive() {
        let (urls, server) = serve_candidate_bodies(vec![
            b"not an archive".to_vec(),
            tar_gz_entry("package/.osdk-manifest.json", b"conflict"),
            tar_gz_bytes(b"extracted"),
        ]);
        let successful_url = urls[2].clone();
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(&temp);
        dirs.ensure().unwrap();
        let cas = Cas::new(dirs.store.clone());
        let client = reqwest::Client::new();
        let plan = InstallPlan {
            tool: "extract-fallback".into(),
            version: "1.0.0".into(),
            urls,
            file_name: "tool.tgz".into(),
            kind: ArchiveKind::TarGz,
            checksum: None,
            strip_root: true,
            subdir: None,
        };
        let ctx = PipelineCtx {
            client: &client,
            dirs: &dirs,
            cas: &cas,
            link_mode: LinkMode::Copy,
            show_progress: false,
            offline: false,
            require_checksums: false,
        };

        let cache = artifact_cache_path(&dirs, &plan.tool, &plan.version, &plan.file_name).unwrap();
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        let conflict = tar_gz_entry("package/.osdk-artifact.json", b"conflict");
        std::fs::write(&cache, &conflict).unwrap();
        let offline = PipelineCtx {
            offline: true,
            ..ctx
        };
        let error = run(&plan, &offline).await.unwrap_err();
        assert!(error.to_string().contains(ARTIFACT_RECEIPT_FILE));
        assert_eq!(std::fs::read(&cache).unwrap(), conflict);
        assert!(!is_installed(&dirs, &plan.tool, &plan.version));

        let install = run(&plan, &ctx).await.unwrap();
        server.join().unwrap();
        assert_eq!(
            std::fs::read(install.join("bin/tool")).unwrap(),
            b"extracted"
        );
        assert_eq!(
            artifact_receipt(&dirs, "extract-fallback", "1.0.0")
                .unwrap()
                .url,
            successful_url
        );
    }

    #[tokio::test]
    async fn offline_single_binary_cache_miss_names_the_download_without_its_url() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = test_dirs(&temp);
        dirs.ensure().unwrap();
        let error = install_single_binary(
            &reqwest::Client::new(),
            &dirs,
            "fixture",
            "1.0.0",
            &["https://example.test/download?token=secret".into()],
            "tool",
            "tool.bin#secret",
            crate::platform::Os::Linux,
            None,
            false,
            true,
            false,
            None,
        )
        .await
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("fixture@1.0.0 (tool.bin)"), "{message}");
        assert!(message.contains("without --offline"), "{message}");
        assert!(!message.contains("secret"), "{message}");
        assert!(!is_installed(&dirs, "fixture", "1.0.0"));
    }

    #[tokio::test]
    async fn single_binary_falls_back_when_a_source_serves_the_wrong_checksum() {
        let good = b"verified executable".to_vec();
        let temp = tempfile::tempdir().unwrap();
        let expected_path = temp.path().join("expected.bin");
        std::fs::write(&expected_path, &good).unwrap();
        let checksum = Checksum {
            algo: HashAlgo::Sha256,
            hex: verify::hash_file(&expected_path, HashAlgo::Sha256).unwrap(),
        };
        let (urls, server) = serve_candidate_bodies(vec![b"wrong bytes".to_vec(), good]);
        let successful_url = urls[1].clone();
        let dirs = test_dirs(&temp);
        dirs.ensure().unwrap();

        install_single_binary(
            &reqwest::Client::new(),
            &dirs,
            "binary-fallback",
            "1.0.0",
            &urls,
            "tool",
            "tool.bin",
            crate::platform::Os::Linux,
            Some(&checksum),
            false,
            false,
            true,
            None,
        )
        .await
        .unwrap();
        server.join().unwrap();
        assert_eq!(
            std::fs::read(
                dirs.install_path("binary-fallback", "1.0.0")
                    .join("bin/tool")
            )
            .unwrap(),
            b"verified executable"
        );
        assert_eq!(
            artifact_receipt(&dirs, "binary-fallback", "1.0.0")
                .unwrap()
                .url,
            successful_url
        );
    }

    #[test]
    fn diagnostic_filenames_hide_url_suffixes_and_escape_control_characters() {
        assert_eq!(diagnostic_filename("sdk.zip?key=secret#v"), "sdk.zip");
        assert_eq!(diagnostic_filename("sdk.zip#secret"), "sdk.zip");
        assert_eq!(diagnostic_filename("sdk\n.zip"), r"sdk\n.zip");
        assert_eq!(diagnostic_filename("?key=secret"), "[redacted]");
    }

    #[test]
    fn scratch_paths_sanitize_namespaced_tool_ids() {
        let temporary = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temporary.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temporary.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temporary.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();

        assert_eq!(
            scratch_path(&dirs, "github:example/tool", "1.2.3"),
            dirs.tmp()
                .join("github")
                .join("example")
                .join("tool")
                .join(format!("1.2.3-{}", std::process::id()))
        );
    }

    #[test]
    fn version_derived_scratch_and_lock_paths_stay_under_managed_roots() {
        let temporary = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temporary.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temporary.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temporary.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();

        for version in ["../../outside", "/outside", r"..\..\outside"] {
            assert!(scratch_path(&dirs, "tool", version).starts_with(dirs.tmp().join("tool")));
            assert!(install_lock_path(&dirs, "tool", version).starts_with(dirs.lock_dir("tool")));
        }

        for (left, right) in [
            ("release/2026", "release_2026"),
            (r"release\2026", "release_2026"),
            ("release%2F2026", "release/2026"),
        ] {
            assert_ne!(
                dirs.install_path("tool", left),
                dirs.install_path("tool", right)
            );
            assert_ne!(
                scratch_path(&dirs, "tool", left),
                scratch_path(&dirs, "tool", right)
            );
            assert_ne!(
                install_lock_path(&dirs, "tool", left),
                install_lock_path(&dirs, "tool", right)
            );
            assert_ne!(
                artifact_cache_path(&dirs, "tool", left, "tool.tar.gz").unwrap(),
                artifact_cache_path(&dirs, "tool", right, "tool.tar.gz").unwrap()
            );
        }
    }

    #[test]
    fn artifact_cache_rejects_unsafe_filenames_without_touching_sentinels() {
        let temporary = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temporary.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temporary.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temporary.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        let sentinel = temporary.path().join("outside.tar.gz");
        std::fs::write(&sentinel, b"keep").unwrap();

        for name in [
            "../../outside.tar.gz",
            "/outside.tar.gz",
            r"..\outside.tar.gz",
            r"C:\outside.tar.gz",
            ".",
            "..",
        ] {
            assert!(artifact_cache_path(&dirs, "tool", "1.0.0", name).is_err());
        }
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
        assert!(artifact_cache_path(&dirs, "tool", "1.0.0", "tool.tar.gz")
            .unwrap()
            .starts_with(dirs.downloads()));
    }

    #[tokio::test]
    async fn offline_install_uses_cached_archive() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let archive = dirs
            .downloads()
            .join("fixture")
            .join("1.0.0")
            .join("fixture.tgz");
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        {
            let file = std::fs::File::create(&archive).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut tar = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            let contents = b"offline";
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, "package/bin/tool", &contents[..])
                .unwrap();
            tar.finish().unwrap();
        }
        let checksum = Checksum {
            algo: HashAlgo::Sha256,
            hex: verify::hash_file(&archive, HashAlgo::Sha256).unwrap(),
        };
        let cas = Cas::new(dirs.store.clone());
        let plan = InstallPlan {
            tool: "fixture".into(),
            version: "1.0.0".into(),
            urls: vec!["http://127.0.0.1:9/never-requested".into()],
            file_name: "fixture.tgz".into(),
            kind: ArchiveKind::TarGz,
            checksum: Some(checksum),
            strip_root: true,
            subdir: None,
        };
        let client = reqwest::Client::new();
        let ctx = PipelineCtx {
            client: &client,
            dirs: &dirs,
            cas: &cas,
            link_mode: LinkMode::Copy,
            show_progress: false,
            offline: true,
            require_checksums: true,
        };

        let install = run(&plan, &ctx).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(install.join("bin/tool")).unwrap(),
            "offline"
        );
        assert!(install.join(COMPLETE_MARKER).is_file());
        assert!(checksum_cache_path(&archive).is_file());
        assert_eq!(
            artifact_receipt(&dirs, "fixture", "1.0.0").unwrap(),
            ArtifactReceipt {
                url: "http://127.0.0.1:9/never-requested".into(),
                file_name: "fixture.tgz".into(),
                checksum: Some(format!(
                    "sha256:{}",
                    verify::hash_file(&archive, HashAlgo::Sha256).unwrap()
                )),
                evidence: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn required_checksum_rejects_unverified_archive() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let archive = dirs
            .downloads()
            .join("fixture")
            .join("2.0.0")
            .join("fixture.tgz");
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        std::fs::write(&archive, b"not-read-before-checksum-gate").unwrap();
        let cas = Cas::new(dirs.store.clone());
        let client = reqwest::Client::new();
        let plan = InstallPlan {
            tool: "fixture".into(),
            version: "2.0.0".into(),
            urls: vec!["http://127.0.0.1:9/never-requested".into()],
            file_name: "fixture.tgz".into(),
            kind: ArchiveKind::TarGz,
            checksum: None,
            strip_root: true,
            subdir: None,
        };
        let strict = PipelineCtx {
            client: &client,
            dirs: &dirs,
            cas: &cas,
            link_mode: LinkMode::Copy,
            show_progress: false,
            offline: true,
            require_checksums: true,
        };
        let error = run(&plan, &strict).await.unwrap_err();
        assert!(error.to_string().contains("checksum required"));
        assert!(!error.to_string().contains("--offline"));

        let permissive = PipelineCtx {
            require_checksums: false,
            ..strict
        };
        let error = run(&plan, &permissive).await.unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error:?}");
        assert!(
            error.to_string().contains("fixture@2.0.0 (fixture.tgz)"),
            "{error}"
        );
        assert!(error.to_string().contains("--offline"), "{error}");

        let expected = Checksum {
            algo: HashAlgo::Sha256,
            hex: "0".repeat(64),
        };
        write_cached_checksum(&archive, &expected);
        let error = run(&plan, &permissive).await.unwrap_err();
        assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
        assert!(!error.to_string().contains("--offline"));
        assert_eq!(read_cached_checksum(&archive), Some(expected));

        // Re-fetching identical, digest-matching bytes will not repair the archive.
        let checked = Checksum {
            algo: HashAlgo::Sha256,
            hex: verify::hash_file(&archive, HashAlgo::Sha256).unwrap(),
        };
        write_cached_checksum(&archive, &checked);
        let error = run(&plan, &permissive).await.unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error:?}");
        assert!(
            error.to_string().contains("fixture@2.0.0 (fixture.tgz)"),
            "{error}"
        );
        assert!(!error.to_string().contains("without --offline"));
        assert_eq!(read_cached_checksum(&archive), Some(checked));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_install_commits_once_and_failure_never_marks_complete() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        let archive = artifact_cache_path(&dirs, "contract", "1.0.0", "contract.tgz").unwrap();
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        {
            let file = std::fs::File::create(&archive).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let contents = b"contract";
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "root/bin/tool", &contents[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let checksum = verify::hash_file(&archive, HashAlgo::Sha256).unwrap();
        let plan = std::sync::Arc::new(InstallPlan {
            tool: "contract".into(),
            version: "1.0.0".into(),
            urls: vec!["https://invalid.example/contract.tgz".into()],
            file_name: "contract.tgz".into(),
            kind: ArchiveKind::TarGz,
            checksum: Some(Checksum {
                algo: HashAlgo::Sha256,
                hex: checksum,
            }),
            strip_root: true,
            subdir: None,
        });
        let client = reqwest::Client::new();
        let cas = std::sync::Arc::new(Cas::new(dirs.store.clone()));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let plan = plan.clone();
            let dirs = dirs.clone();
            let client = client.clone();
            let cas = cas.clone();
            handles.push(tokio::spawn(async move {
                let context = PipelineCtx {
                    client: &client,
                    dirs: &dirs,
                    cas: &cas,
                    link_mode: LinkMode::Copy,
                    show_progress: false,
                    offline: true,
                    require_checksums: true,
                };
                run(&plan, &context).await
            }));
        }
        for handle in handles {
            assert!(handle.await.unwrap().is_ok());
        }
        let install = dirs.install_path("contract", "1.0.0");
        assert!(install.join(COMPLETE_MARKER).is_file());
        assert_eq!(
            std::fs::read(install.join("bin/tool")).unwrap(),
            b"contract"
        );

        let bad_archive = artifact_cache_path(&dirs, "contract", "2.0.0", "bad.tgz").unwrap();
        std::fs::create_dir_all(bad_archive.parent().unwrap()).unwrap();
        std::fs::write(&bad_archive, b"not an archive").unwrap();
        let bad = InstallPlan {
            tool: "contract".into(),
            version: "2.0.0".into(),
            urls: vec!["https://invalid.example/bad.tgz".into()],
            file_name: "bad.tgz".into(),
            kind: ArchiveKind::TarGz,
            checksum: Some(Checksum {
                algo: HashAlgo::Sha256,
                hex: verify::hash_file(&bad_archive, HashAlgo::Sha256).unwrap(),
            }),
            strip_root: true,
            subdir: None,
        };
        let context = PipelineCtx {
            client: &client,
            dirs: &dirs,
            cas: &cas,
            link_mode: LinkMode::Copy,
            show_progress: false,
            offline: true,
            require_checksums: true,
        };
        assert!(run(&bad, &context).await.is_err());
        assert!(!dirs
            .install_path("contract", "2.0.0")
            .join(COMPLETE_MARKER)
            .exists());
    }

    #[test]
    fn corrupt_receipt_is_not_trusted_as_artifact_identity() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        let install = dirs.install_path("tool", "1.0.0");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(ARTIFACT_RECEIPT_FILE), b"{broken").unwrap();
        assert!(artifact_receipt(&dirs, "tool", "1.0.0").is_none());
    }

    #[test]
    fn oversized_receipt_is_not_trusted_as_artifact_identity() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("install");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(
            install.join(ARTIFACT_RECEIPT_FILE),
            vec![b'x'; (ARTIFACT_RECEIPT_MAX_BYTES + 1) as usize],
        )
        .unwrap();
        assert!(artifact_receipt_at(&install).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_receipt_is_not_trusted_as_artifact_identity() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("install");
        std::fs::create_dir_all(&install).unwrap();
        let outside = temp.path().join("receipt.json");
        std::fs::write(
            &outside,
            br#"{"url":"https://example.test/tool","file_name":"tool","evidence":[]}"#,
        )
        .unwrap();
        symlink(&outside, install.join(ARTIFACT_RECEIPT_FILE)).unwrap();
        assert!(artifact_receipt_at(&install).is_none());
    }
}

#[cfg(test)]
#[tokio::test]
async fn force_reinstall_clears_only_selected_dynamic_marker() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temp.path().join("data").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temp.path().join("config").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temp.path().join("cache").display().to_string()),
        _ => None,
    })
    .unwrap();
    let mut installs = Vec::new();
    for version in ["1.0.0", "2.0.0"] {
        let identity = crate::tool::InstallIdentity::new(
            "go:example.com/tool",
            version,
            crate::platform::Platform::current().to_string(),
            crate::tool::InstallScope::Isolated,
            &std::collections::BTreeMap::new(),
            vec![],
            std::collections::BTreeMap::new(),
        )
        .unwrap();
        let locator = crate::dirs::InstallLocator::new(&dirs, identity.clone()).unwrap();
        std::fs::create_dir_all(locator.install_root()).unwrap();
        std::fs::write(locator.install_root().join(COMPLETE_MARKER), b"").unwrap();
        installs.push((identity, locator.install_root().to_path_buf()));
    }
    clear_dynamic_complete_marker(&dirs, installs[0].0.clone())
        .await
        .unwrap();
    assert!(!installs[0].1.join(COMPLETE_MARKER).exists());
    assert!(installs[1].1.join(COMPLETE_MARKER).is_file());
    assert!(installs[0].1.is_dir());
}
