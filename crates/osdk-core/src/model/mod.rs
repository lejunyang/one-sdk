//! Model references, immutable snapshot manifests, and local materialization.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::dirs::{create_dir_all, sanitize_tool_id, Dirs};
use crate::error::{Error, Result};
use crate::lock::FileLock;
use crate::pipeline::verify::{hash_file, HashAlgo};
use crate::store::link::LinkMode;
use crate::store::manifest::{FileEntry, Manifest};
use crate::store::Cas;

pub mod env;
pub mod local;
pub mod provider;
pub mod pull;
pub mod refs;
pub mod source;
pub mod view;

pub(crate) const MODEL_MANIFEST_FILE: &str = ".osdk-model.json";
const KEPT_SNAPSHOTS_FILE: &str = ".osdk-kept.json";
const CURRENT_FILE: &str = "current.json";
/// Stable directory name resolving to the current snapshot.
///
/// The snapshot directory is named by a content hash that includes the file
/// selection, so `--include` changing produces a new directory and any path
/// written into an external config silently stops matching. Consumers need one
/// path that does not move: ComfyUI's `extra_model_paths.yaml`, llama.cpp's
/// `-m`, and `--model` for vLLM all take a path and keep it.
const CURRENT_LINK: &str = "current";
const COMPLETE_MARKER: &str = ".osdk-complete";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderId {
    #[serde(rename = "huggingface", alias = "hugging-face", alias = "hf")]
    HuggingFace,
    #[serde(rename = "modelscope", alias = "model-scope", alias = "ms")]
    ModelScope,
    #[serde(rename = "civitai", alias = "civi")]
    Civitai,
    /// Machine-local imported bytes. Not accepted by `ModelRef` or online sources.
    #[serde(rename = "local")]
    Local,
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HuggingFace => "huggingface",
            Self::ModelScope => "modelscope",
            Self::Civitai => "civitai",
            Self::Local => "local",
        }
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Semantic role of model bytes. Optional for backwards compatibility and for
/// repositories that contain several unrelated components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelKind {
    Checkpoint,
    Lora,
    Vae,
    TextEncoder,
    DiffusionModel,
    Controlnet,
    Upscaler,
    Embedding,
    Other,
}

impl ModelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checkpoint => "checkpoint",
            Self::Lora => "lora",
            Self::Vae => "vae",
            Self::TextEncoder => "text-encoder",
            Self::DiffusionModel => "diffusion-model",
            Self::Controlnet => "controlnet",
            Self::Upscaler => "upscaler",
            Self::Embedding => "embedding",
            Self::Other => "other",
        }
    }
}

impl std::fmt::Display for ModelKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for ModelKind {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "checkpoint" | "checkpoints" => Ok(Self::Checkpoint),
            "lora" | "loras" => Ok(Self::Lora),
            "vae" => Ok(Self::Vae),
            "text-encoder" | "text_encoder" | "textencoder" => Ok(Self::TextEncoder),
            "diffusion-model" | "diffusion_model" | "unet" => Ok(Self::DiffusionModel),
            "controlnet" | "control-net" => Ok(Self::Controlnet),
            "upscaler" | "upscale-model" => Ok(Self::Upscaler),
            "embedding" | "embeddings" => Ok(Self::Embedding),
            "other" => Ok(Self::Other),
            other => Err(Error::config(format!(
                "unknown model kind `{other}` (expected checkpoint|lora|vae|text-encoder|diffusion-model|controlnet|upscaler|embedding|other)"
            ))),
        }
    }
}

impl std::str::FromStr for ProviderId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hf" | "huggingface" | "hugging-face" => Ok(Self::HuggingFace),
            "ms" | "modelscope" | "model-scope" => Ok(Self::ModelScope),
            "civitai" | "civi" => Ok(Self::Civitai),
            other => Err(Error::config(format!(
                "unknown model provider `{other}` (expected huggingface|modelscope|civitai)"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: ProviderId,
    pub repository: String,
    pub revision: String,
}

impl ModelRef {
    pub fn parse(value: &str) -> Result<Self> {
        let (provider, rest) = value.split_once(':').ok_or_else(|| {
            Error::config(format!(
                "invalid model reference `{value}` (expected hf:owner/repo@revision or civitai:model-id@model-version-id)"
            ))
        })?;
        if provider.trim().eq_ignore_ascii_case("local") {
            return Err(Error::config(
                "local model references are not supported; use `osdk model import`",
            ));
        }
        let provider = provider.parse()?;
        let (repository, revision) = match rest.rsplit_once('@') {
            Some(parts) => parts,
            None if provider == ProviderId::Civitai => {
                return Err(Error::config(
                    "Civitai references require both model and version ids: civitai:<model-id>@<version-id>",
                ));
            }
            None => (rest, default_revision(provider)),
        };
        validate_repository(provider, repository)?;
        if revision.trim().is_empty() {
            return Err(Error::config("model revision cannot be empty"));
        }
        if provider == ProviderId::Civitai && !revision.parse::<u64>().is_ok_and(|value| value > 0)
        {
            return Err(Error::config(
                "Civitai model version id must be a positive integer",
            ));
        }
        Ok(Self {
            provider,
            repository: repository.to_string(),
            revision: revision.to_string(),
        })
    }
}

impl std::fmt::Display for ModelRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}:{}@{}",
            self.provider, self.repository, self.revision
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelFile {
    pub path: String,
    pub size: u64,
    pub cas_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotManifest {
    pub schema: u32,
    pub name: String,
    pub provider: ProviderId,
    pub repository: String,
    pub requested_revision: String,
    pub revision: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ModelKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from: Option<String>,
    pub files: Vec<ModelFile>,
    pub created_at: u64,
    /// Older snapshots may still be shared by projects that have never registered.
    #[serde(default)]
    pub prune_eligible: bool,
}

#[derive(Debug, Clone)]
pub struct SnapshotIdentity {
    pub name: String,
    pub provider: ProviderId,
    pub repository: String,
    pub requested_revision: String,
    pub revision: String,
    pub endpoint: String,
    pub variant: Option<String>,
    pub kind: Option<ModelKind>,
    pub family: Option<String>,
    pub derived_from: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DownloadedModelFile {
    pub path: String,
    pub source: PathBuf,
    pub size: u64,
    pub sha256: Option<String>,
    pub etag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CurrentSnapshot {
    snapshot: String,
}

#[derive(Debug, Clone)]
pub struct InstalledModel {
    pub manifest: SnapshotManifest,
    pub path: PathBuf,
}

impl InstalledModel {
    pub fn snapshot_key(&self) -> &str {
        self.path
            .file_name()
            .and_then(|key| key.to_str())
            .expect("snapshot directory has a UTF-8 key")
    }

    pub fn verify(&self) -> Result<()> {
        for file in &self.manifest.files {
            let path = self.path.join(safe_relative_path(&file.path)?);
            let actual = crate::store::hash_file(&path)?;
            if actual != file.cas_hash {
                return Err(Error::ChecksumMismatch {
                    name: file.path.clone(),
                    expected: file.cas_hash.clone(),
                    actual,
                });
            }
            if let Some(expected) = file.sha256.as_deref() {
                let actual = hash_file(&path, HashAlgo::Sha256)?;
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(Error::ChecksumMismatch {
                        name: file.path.clone(),
                        expected: expected.to_string(),
                        actual,
                    });
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct SnapshotEntry {
    pub snapshot: String,
    pub path: PathBuf,
    pub manifest: Result<SnapshotManifest>,
}

pub struct ModelStore {
    pub(crate) dirs: Dirs,
    cas: Arc<Cas>,
    pub(crate) link_mode: LinkMode,
}

impl ModelStore {
    pub fn new(dirs: Dirs, cas: Arc<Cas>, link_mode: LinkMode) -> Self {
        Self {
            dirs,
            cas,
            link_mode,
        }
    }

    pub fn publish(
        &self,
        identity: SnapshotIdentity,
        mut files: Vec<DownloadedModelFile>,
    ) -> Result<InstalledModel> {
        validate_model_name(&identity.name)?;
        validate_repository(identity.provider, &identity.repository)?;
        validate_model_metadata(identity.family.as_deref(), identity.derived_from.as_deref())?;
        if files.is_empty() {
            return Err(Error::other("model snapshot contains no files"));
        }
        files.sort_by(|left, right| left.path.cmp(&right.path));
        if files.windows(2).any(|pair| pair[0].path == pair[1].path) {
            return Err(Error::other("model snapshot contains duplicate file paths"));
        }

        let model_root = self.model_root(&identity.name);
        let snapshots = model_root.join("snapshots");
        create_dir_all(&snapshots)?;
        let snapshot = snapshot_key(&identity, &files);
        let destination = snapshots.join(&snapshot);
        let lock_path = model_root.join(".locks").join(format!("{snapshot}.lock"));
        let _lock = FileLock::acquire(&lock_path)?;

        // A manifest can survive a lost/corrupted materialized file. Verify the
        // actual snapshot before the fast path so CAS-backed offline replay can
        // rebuild it transactionally without discarding the old tree first.
        let intact = destination.join(COMPLETE_MARKER).is_file()
            && files.iter().all(|file| {
                let Ok(relative) = safe_relative_path(&file.path) else {
                    return false;
                };
                let path = destination.join(relative);
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    return false;
                };
                metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.len() == file.size
                    && file.sha256.as_ref().is_some_and(|expected| {
                        hash_file(&path, HashAlgo::Sha256)
                            .is_ok_and(|actual| actual.eq_ignore_ascii_case(expected))
                    })
            });
        if intact {
            self.write_current(&model_root, &snapshot)?;
            return self.load_path(&destination);
        }
        self.protect_existing_snapshot(&destination, &files)?;
        // Repairing an existing snapshot does not establish its provenance.
        let prune_eligible = !destination.exists()
            || self
                .load_path(&destination)
                .is_ok_and(|installed| installed.manifest.prune_eligible);

        let _publication = self.cas.begin_publication()?;
        let temporary = snapshots.join(format!(".{snapshot}.tmp-{}", std::process::id()));
        if temporary.exists() {
            std::fs::remove_dir_all(&temporary).map_err(|error| Error::io(&temporary, error))?;
        }
        create_dir_all(&temporary)?;

        let mut model_files = Vec::with_capacity(files.len());
        let mut cas_manifest = Manifest::new(
            format!("model:{}", identity.name),
            snapshot.clone(),
            self.link_mode.to_string(),
        );
        let result = (|| {
            for file in files {
                let relative = safe_relative_path(&file.path)?;
                let actual_size = std::fs::metadata(&file.source)
                    .map_err(|error| Error::io(&file.source, error))?
                    .len();
                if actual_size != file.size {
                    return Err(Error::other(format!(
                        "model file size mismatch for {}: expected {}, got {}",
                        file.path, file.size, actual_size
                    )));
                }
                if let Some(expected) = file.sha256.as_deref() {
                    crate::pipeline::verify::verify_file(
                        &file.source,
                        expected,
                        HashAlgo::Sha256,
                        &file.path,
                    )?;
                }
                let (cas_hash, _, _) = self.cas.ingest_preserve(&file.source)?;
                let destination_file = temporary.join(&relative);
                self.cas
                    .materialize_object(&cas_hash, &destination_file, self.link_mode)?;
                model_files.push(ModelFile {
                    path: file.path.clone(),
                    size: file.size,
                    cas_hash: cas_hash.clone(),
                    sha256: file.sha256,
                    etag: file.etag,
                });
                cas_manifest.files.push(FileEntry {
                    path: file.path,
                    hash: Some(cas_hash),
                    mode: 0o644,
                    symlink: None,
                });
            }

            model_files.sort_by(|left, right| left.path.cmp(&right.path));
            cas_manifest
                .files
                .sort_by(|left, right| left.path.cmp(&right.path));
            cas_manifest.save(&temporary)?;
            let manifest = SnapshotManifest {
                schema: 1,
                name: identity.name,
                provider: identity.provider,
                repository: identity.repository,
                requested_revision: identity.requested_revision,
                revision: identity.revision,
                endpoint: identity.endpoint,
                variant: identity.variant,
                kind: identity.kind,
                family: identity.family,
                derived_from: identity.derived_from,
                files: model_files,
                created_at: crate::source::now_secs(),
                prune_eligible,
            };
            write_json_atomic(&temporary.join(MODEL_MANIFEST_FILE), &manifest)?;
            std::fs::write(temporary.join(COMPLETE_MARKER), b"")
                .map_err(|error| Error::io(temporary.join(COMPLETE_MARKER), error))?;
            // Retain the prior known snapshot until both publication and the
            // current pointer commit succeed. Never destroy it before rename.
            let previous = if destination.exists() {
                let reservation = tempfile::Builder::new()
                    .prefix(".rollback-")
                    .tempdir_in(&snapshots)
                    .map_err(|error| Error::io(&snapshots, error))?;
                let path = reservation.path().to_path_buf();
                drop(reservation);
                std::fs::rename(&destination, &path)
                    .map_err(|error| Error::io(&destination, error))?;
                Some(path)
            } else {
                None
            };
            let publication = std::fs::rename(&temporary, &destination)
                .map_err(|error| Error::io(&destination, error))
                .and_then(|()| self.write_current(&model_root, &snapshot));
            if let Err(error) = publication {
                if let Some(previous) = &previous {
                    if destination.exists() {
                        std::fs::rename(&destination, &temporary).map_err(|rollback| Error::other(format!("model publication failed ({error}); cannot park replacement ({rollback}); original retained at {}", previous.display())))?;
                    }
                    std::fs::rename(previous, &destination).map_err(|rollback| Error::other(format!("model publication failed ({error}); rollback failed ({rollback}); original retained at {}", previous.display())))?;
                }
                return Err(error);
            }
            if let Some(previous) = previous {
                if let Err(error) = std::fs::remove_dir_all(&previous) {
                    tracing::warn!(%error, path = %previous.display(), "published model; previous snapshot cleanup deferred");
                }
            }
            Ok(InstalledModel {
                manifest,
                path: destination.clone(),
            })
        })();

        if result.is_err() {
            let _ = std::fs::remove_dir_all(&temporary);
        }
        result
    }

    /// A repair may restore absent files, but must not replace extra or edited
    /// user content. Existing owned metadata can be regenerated after commit.
    fn protect_existing_snapshot(&self, root: &Path, files: &[DownloadedModelFile]) -> Result<()> {
        let metadata = match std::fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(Error::io(root, error)),
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error::other(
                "refusing to replace a linked/non-directory model snapshot",
            ));
        }
        let mut expected = std::collections::BTreeMap::new();
        for file in files {
            let relative = safe_relative_path(&file.path)?;
            expected.insert(relative.to_string_lossy().replace('\\', "/"), file);
        }
        for item in walkdir::WalkDir::new(root).follow_links(false) {
            let item = item.map_err(|error| Error::other(format!("model repair scan: {error}")))?;
            if item.file_type().is_dir() {
                continue;
            }
            let relative = item
                .path()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if [
                MODEL_MANIFEST_FILE,
                crate::store::manifest::MANIFEST_FILE,
                COMPLETE_MARKER,
            ]
            .contains(&relative.as_str())
                && item.file_type().is_file()
            {
                continue;
            }
            let Some(file) = expected.get(&relative) else {
                return Err(Error::other(format!(
                    "refusing model repair with untracked data: {}",
                    item.path().display()
                )));
            };
            let expected_hash = crate::store::hash_file(&file.source)?;
            if item.file_type().is_symlink() {
                let actual = dunce::canonicalize(item.path())
                    .map_err(|error| Error::io(item.path(), error))?;
                let object = self.cas.object_path(&expected_hash);
                let object =
                    dunce::canonicalize(&object).map_err(|error| Error::io(&object, error))?;
                if actual != object {
                    return Err(Error::other(format!(
                        "refusing model repair with modified link: {}",
                        item.path().display()
                    )));
                }
            } else if !item.file_type().is_file() {
                return Err(Error::other("refusing model repair of a special file"));
            }
            if crate::store::hash_file(item.path())? != expected_hash {
                return Err(Error::other(format!(
                    "refusing model repair with modified data: {}",
                    item.path().display()
                )));
            }
        }
        Ok(())
    }

    pub fn current(&self, name: &str) -> Result<InstalledModel> {
        let marker_path = self.model_root(name).join(CURRENT_FILE);
        let snapshot = self.current_snapshot(name)?.ok_or_else(|| {
            Error::io(
                marker_path,
                std::io::Error::from(std::io::ErrorKind::NotFound),
            )
        })?;
        self.load_path(&self.model_root(name).join("snapshots").join(snapshot))
    }

    pub fn current_snapshot(&self, name: &str) -> Result<Option<String>> {
        validate_model_name(name)?;
        let path = self.model_root(name).join(CURRENT_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io(&path, error)),
        };
        let pointer: CurrentSnapshot = serde_json::from_slice(&bytes)?;
        Ok(Some(pointer.snapshot))
    }

    /// Enumerate published snapshot directories, retaining errors for incomplete
    /// entries. Publication scratch and rollback directories use hidden names.
    pub fn snapshots(&self, name: &str) -> Result<Vec<SnapshotEntry>> {
        validate_model_name(name)?;
        let root = self.model_root(name).join("snapshots");
        crate::cache::downloads::safe_path(&self.dirs.models(), &root)?;
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(Error::io(&root, error)),
        };
        let mut snapshots = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| Error::io(&root, error))?;
            let snapshot = entry.file_name().to_string_lossy().into_owned();
            if snapshot.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let metadata = path
                .symlink_metadata()
                .map_err(|error| Error::io(&path, error))?;
            let manifest = if metadata.is_dir() && !crate::store::dirlink::is_link(&metadata) {
                self.load_path(&path).map(|installed| installed.manifest)
            } else {
                Err(Error::other(format!(
                    "invalid model snapshot directory: {}",
                    path.display()
                )))
            };
            snapshots.push(SnapshotEntry {
                snapshot,
                path,
                manifest,
            });
        }
        snapshots.sort_by(|left, right| left.snapshot.cmp(&right.snapshot));
        Ok(snapshots)
    }

    fn kept_snapshots(&self, name: &str) -> Result<BTreeSet<String>> {
        let path = self.model_root(name).join(KEPT_SNAPSHOTS_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                Error::other(format!(
                    "invalid kept snapshots at {}: {error}",
                    path.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(error) => Err(Error::io(&path, error)),
        }
    }

    /// The registry lock serializes this with prune and explicit model removal.
    fn keep_snapshots(&self, name: &str, keys: &BTreeSet<String>) -> Result<()> {
        let snapshots = self.snapshots(name)?;
        let mut kept = self.kept_snapshots(name)?;
        let previous_count = kept.len();
        kept.extend(
            snapshots
                .into_iter()
                .map(|entry| entry.snapshot)
                .filter(|key| keys.contains(key)),
        );
        if kept.len() > previous_count {
            write_json_atomic(&self.model_root(name).join(KEPT_SNAPSHOTS_FILE), &kept)?;
        }
        Ok(())
    }

    /// Remove a single non-current snapshot. Callers serialize changes to the
    /// model's current pointer while planning and applying removals.
    pub fn remove_snapshot(&self, name: &str, snapshot: &str) -> Result<bool> {
        validate_model_name(name)?;
        if !valid_snapshot_key(snapshot) {
            return Err(Error::other(format!(
                "invalid model snapshot key: {snapshot}"
            )));
        }
        let root = self.model_root(name);
        let lock_path = root.join(".locks").join(format!("{snapshot}.lock"));
        let path = root.join("snapshots").join(snapshot);
        crate::cache::downloads::safe_path(&self.dirs.models(), &path)?;
        if !path.try_exists().map_err(|error| Error::io(&path, error))? {
            return Ok(false);
        }
        let _lock = FileLock::acquire(lock_path)?;
        if self.current_snapshot(name)?.as_deref() == Some(snapshot) {
            return Err(Error::other(format!(
                "cannot remove current snapshot of model {name}"
            )));
        }
        crate::fs::remove_dir_all_forced(&path).map_err(|error| Error::io(&path, error))?;
        Ok(true)
    }

    pub fn list(&self) -> Result<Vec<InstalledModel>> {
        let root = self.dirs.models();
        if !root.is_dir() {
            return Ok(Vec::new());
        }
        let mut installed = Vec::new();
        for entry in std::fs::read_dir(&root).map_err(|error| Error::io(&root, error))? {
            let entry = entry.map_err(|error| Error::io(&root, error))?;
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if let Ok(model) = self.current(&name) {
                installed.push(model);
            }
        }
        installed.sort_by(|left, right| left.manifest.name.cmp(&right.manifest.name));
        Ok(installed)
    }

    pub fn verify(&self, name: &str) -> Result<SnapshotManifest> {
        let installed = self.current(name)?;
        installed.verify()?;
        Ok(installed.manifest)
    }

    pub fn remove(&self, name: &str) -> Result<bool> {
        validate_model_name(name)?;
        let root = self.model_root(name);
        if !root.exists() {
            return Ok(false);
        }
        // Take the link out explicitly, then delete the tree.
        //
        // This is belt-and-braces, and the measurement says so: dropping it
        // changes no observable outcome. `remove_dir_all` does not follow
        // symlinks -- a documented guarantee, hardened after CVE-2022-21658 -- and
        // for a Windows junction, where std documents nothing, it was measured
        // here to remove the root while leaving the junction's target fully
        // intact, including when the junction dangles. (.NET's
        // `Directory.Delete(recursive)` refuses outright instead, which is why the
        // exact API had to be measured rather than reasoned about.)
        //
        // Kept anyway for one narrow reason: on Windows the safe outcome rests on
        // undocumented behaviour, so the teardown order stays ours rather than
        // depending on it. No test can distinguish this line's presence today --
        // removing it leaves the suite green, which is a fact about the line
        // being inert, not about the suite being weak.
        crate::store::dirlink::remove(&root.join(CURRENT_LINK))
            .map_err(|error| Error::io(root.join(CURRENT_LINK), error))?;
        crate::fs::remove_dir_all_forced(&root).map_err(|error| Error::io(&root, error))?;
        Ok(true)
    }

    fn model_root(&self, name: &str) -> PathBuf {
        self.dirs.models().join(sanitize_tool_id(name))
    }

    fn load_path(&self, path: &Path) -> Result<InstalledModel> {
        if !path.join(COMPLETE_MARKER).is_file() {
            return Err(Error::other(format!(
                "model snapshot is incomplete: {}",
                path.display()
            )));
        }
        let manifest_path = path.join(MODEL_MANIFEST_FILE);
        let bytes =
            std::fs::read(&manifest_path).map_err(|error| Error::io(&manifest_path, error))?;
        Ok(InstalledModel {
            manifest: serde_json::from_slice(&bytes)?,
            path: path.to_path_buf(),
        })
    }

    fn write_current(&self, model_root: &Path, snapshot: &str) -> Result<()> {
        write_json_atomic(
            &model_root.join(CURRENT_FILE),
            &CurrentSnapshot {
                snapshot: snapshot.to_string(),
            },
        )?;
        self.point_current_link(model_root, snapshot)
    }

    /// Repoint `<model>/current` at the snapshot just published.
    ///
    /// A junction on Windows and a symlink on Unix: `current.json` is machine
    /// readable but an external tool cannot parse it, and the whole purpose here
    /// is to hand other programs a path.
    ///
    /// A failure is reported, not fatal. The snapshot and `current.json` are
    /// already durable at this point, so refusing the whole publish over a link
    /// would discard a completed download; and `model path` can still answer from
    /// `current.json`. The one case that *is* an error is a real directory
    /// sitting at `current` -- see `dirlink::retarget`.
    fn point_current_link(&self, model_root: &Path, snapshot: &str) -> Result<()> {
        let link = model_root.join(CURRENT_LINK);
        let target = model_root.join("snapshots").join(snapshot);
        if let Err(error) = crate::store::dirlink::retarget(&target, &link) {
            tracing::warn!(
                link = %link.display(),
                target = %target.display(),
                %error,
                "could not update the stable `current` link; `model path` still \
                 resolves through current.json"
            );
        }
        Ok(())
    }

    /// The stable path for a model, if the link is present.
    ///
    /// Returns the link itself rather than the snapshot it resolves to: the
    /// caller wants the name that keeps working after the next pull.
    pub fn stable_path(&self, name: &str) -> Result<PathBuf> {
        validate_model_name(name)?;
        let link = self.model_root(name).join(CURRENT_LINK);
        if crate::store::dirlink::exists(&link) {
            return Ok(link);
        }
        // Absent because this model predates the link, or because creating it
        // failed. Rebuild from the recorded snapshot rather than reporting a
        // missing feature.
        let installed = self.current(name)?;
        let model_root = self.model_root(name);
        if let Some(snapshot) = installed.path.file_name().and_then(|name| name.to_str()) {
            self.point_current_link(&model_root, snapshot)?;
        }
        if crate::store::dirlink::exists(&link) {
            Ok(link)
        } else {
            Err(Error::other(format!(
                "no stable path for model `{name}`: the `current` link could not be created"
            )))
        }
    }
}

fn default_revision(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::HuggingFace => "main",
        ProviderId::ModelScope => "master",
        ProviderId::Civitai => unreachable!("Civitai references require an explicit version id"),
        ProviderId::Local => unreachable!("local models are created only by model import"),
    }
}

fn validate_repository(provider: ProviderId, repository: &str) -> Result<()> {
    if provider == ProviderId::Local {
        return validate_model_name(repository);
    }
    if provider == ProviderId::Civitai {
        if repository.parse::<u64>().is_ok_and(|value| value > 0) {
            return Ok(());
        }
        return Err(Error::config(format!(
            "invalid Civitai model id `{repository}` (expected a positive integer)"
        )));
    }
    let mut parts = repository.split('/');
    let owner = parts.next().unwrap_or_default();
    let repo = parts.next().unwrap_or_default();
    if owner.is_empty()
        || repo.is_empty()
        || parts.next().is_some()
        || [owner, repo].iter().any(|part| {
            matches!(*part, "." | "..")
                || !part
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
        })
    {
        return Err(Error::config(format!(
            "invalid model repository `{repository}` (expected owner/name)"
        )));
    }
    Ok(())
}

pub fn validate_model_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
    {
        return Err(Error::config(format!(
            "invalid model name `{name}` (use letters, digits, dot, dash, or underscore)"
        )));
    }
    Ok(())
}

pub fn effective_model_kind(
    provider: ProviderId,
    declared: Option<ModelKind>,
) -> Option<ModelKind> {
    declared.or_else(|| (provider == ProviderId::Civitai).then_some(ModelKind::Lora))
}
pub fn validate_model_metadata(family: Option<&str>, derived_from: Option<&str>) -> Result<()> {
    validate_metadata_value("family", family, 256)?;
    validate_metadata_value("derived_from", derived_from, 2048)
}

fn validate_metadata_value(label: &str, value: Option<&str>, max_bytes: usize) -> Result<()> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_empty()
        || value != value.trim()
        || value.len() > max_bytes
        || value.chars().any(char::is_control)
    {
        return Err(Error::config(format!(
            "model {label} must be non-empty, trimmed, at most {max_bytes} bytes, and contain no control characters"
        )));
    }
    Ok(())
}

pub fn safe_relative_path(value: &str) -> Result<PathBuf> {
    let path = Path::new(value);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(Error::config(format!("unsafe model file path `{value}`")));
    }
    Ok(path.to_path_buf())
}

fn valid_snapshot_key(key: &str) -> bool {
    key.len() == 24
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn snapshot_key(identity: &SnapshotIdentity, files: &[DownloadedModelFile]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(
        format!(
            "{}\0{}\0{}\0{}\0{}\0{}\0{}",
            identity.provider,
            identity.repository,
            identity.revision,
            identity.variant.as_deref().unwrap_or_default(),
            identity.kind.map(ModelKind::as_str).unwrap_or_default(),
            identity.family.as_deref().unwrap_or_default(),
            identity.derived_from.as_deref().unwrap_or_default()
        )
        .as_bytes(),
    );
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(file.size.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(file.sha256.as_deref().unwrap_or_default().as_bytes());
        hasher.update(b"\0");
        hasher.update(file.etag.as_deref().unwrap_or_default().as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize().to_hex()[..24].to_string()
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    crate::fs::write_atomic(path, &bytes).map_err(|error| Error::io(path, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(root: &Path) -> ModelStore {
        let dirs = Dirs::resolve_from(|key| match key {
            "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
            "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
            "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
            _ => None,
        })
        .unwrap();
        dirs.ensure().unwrap();
        ModelStore::new(
            dirs.clone(),
            Arc::new(Cas::new(dirs.store.clone())),
            LinkMode::Copy,
        )
    }

    #[test]
    fn parses_provider_references_and_defaults() {
        let hf = ModelRef::parse("hf:Qwen/Qwen2.5-7B-Instruct@abc123").unwrap();
        assert_eq!(hf.provider, ProviderId::HuggingFace);
        assert_eq!(hf.revision, "abc123");
        let modelscope = ModelRef::parse("modelscope:Qwen/Qwen2.5-7B-Instruct").unwrap();
        assert_eq!(modelscope.revision, "master");
        let civitai = ModelRef::parse("civitai:456@123").unwrap();
        assert_eq!(civitai.provider, ProviderId::Civitai);
        assert_eq!(civitai.repository, "456");
        assert_eq!(civitai.revision, "123");
        assert!(ModelRef::parse("civi:123").is_err());
        assert!(ModelRef::parse("local:anything@revision")
            .unwrap_err()
            .to_string()
            .contains("use `osdk model import`"));
        assert!(ModelRef::parse("civitai:not-a-number@123").is_err());
        assert!(ModelRef::parse("civitai:456@not-a-number").is_err());
        assert!(ModelRef::parse("hf:../secret").is_err());
    }

    #[test]
    fn publishes_lists_and_verifies_immutable_snapshot() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("config.json");
        std::fs::write(&source, br#"{"model":"fixture"}"#).unwrap();
        let size = std::fs::metadata(&source).unwrap().len();
        let sha256 = hash_file(&source, HashAlgo::Sha256).unwrap();
        let store = store(temporary.path());
        let installed = store
            .publish(
                SnapshotIdentity {
                    name: "fixture".into(),
                    provider: ProviderId::HuggingFace,
                    repository: "owner/repo".into(),
                    requested_revision: "main".into(),
                    revision: "abc123".into(),
                    endpoint: "https://example.test".into(),
                    variant: None,
                    kind: None,
                    family: None,
                    derived_from: None,
                },
                vec![DownloadedModelFile {
                    path: "config.json".into(),
                    source,
                    size,
                    sha256: Some(sha256),
                    etag: Some("etag".into()),
                }],
            )
            .unwrap();

        assert_eq!(
            std::fs::read(installed.path.join("config.json")).unwrap(),
            br#"{"model":"fixture"}"#
        );
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.verify("fixture").unwrap().revision, "abc123");
        std::fs::write(installed.path.join("config.json"), b"tampered").unwrap();
        assert!(store.verify("fixture").is_err());
    }

    #[test]
    fn model_manifests_keep_cas_objects_live() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("weights.bin");
        std::fs::write(&source, b"same weights").unwrap();
        let size = std::fs::metadata(&source).unwrap().len();
        let store = store(temporary.path());
        let installed = store
            .publish(
                SnapshotIdentity {
                    name: "fixture".into(),
                    provider: ProviderId::ModelScope,
                    repository: "owner/repo".into(),
                    requested_revision: "master".into(),
                    revision: "v1".into(),
                    endpoint: "https://example.test".into(),
                    variant: None,
                    kind: None,
                    family: None,
                    derived_from: None,
                },
                vec![DownloadedModelFile {
                    path: "weights.bin".into(),
                    source,
                    size,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();
        let hash = installed.manifest.files[0].cas_hash.clone();
        let (removed, _) = store
            .cas
            .gc_roots(&[&store.dirs.installs, &store.dirs.models()])
            .unwrap();
        assert_eq!(removed, 0);
        assert!(store.cas.object_path(&hash).is_file());
        // A model still records the object independently of its CAS manifest.
        std::fs::remove_file(Manifest::manifest_path(&installed.path)).unwrap();
        assert_eq!(store.cas.gc(&store.dirs.models()).unwrap(), (0, 0));
        assert!(store.cas.has_object(&hash));
        store.remove("fixture").unwrap();
        let (removed, _) = store
            .cas
            .gc_roots(&[&store.dirs.installs, &store.dirs.models()])
            .unwrap();
        assert_eq!(removed, 1);
    }

    /// The stable entry is the whole point of P0-1: an external config records a
    /// path once and keeps working across pulls.
    ///
    /// Reads the produced artifact rather than an exit code -- a `current`
    /// directory existing proves nothing, so this resolves a file *through* the
    /// link and compares bytes.
    #[test]
    fn stable_entry_resolves_to_the_current_snapshot_and_follows_a_new_one() {
        let temporary = tempfile::tempdir().unwrap();
        let store = store(temporary.path());
        let identity = |revision: &str| SnapshotIdentity {
            name: "fixture".into(),
            provider: ProviderId::HuggingFace,
            repository: "owner/repo".into(),
            requested_revision: "main".into(),
            revision: revision.into(),
            endpoint: "https://example.test".into(),
            variant: None,
            kind: None,
            family: None,
            derived_from: None,
        };

        let first_source = temporary.path().join("first.bin");
        std::fs::write(&first_source, b"first-bytes").unwrap();
        let first = store
            .publish(
                identity("rev-one"),
                vec![DownloadedModelFile {
                    path: "weights.bin".into(),
                    source: first_source,
                    size: 11,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();

        let stable = store.stable_path("fixture").unwrap();
        assert!(
            crate::store::dirlink::exists(&stable),
            "`current` must be a link, not a directory"
        );
        assert_eq!(
            std::fs::read(stable.join("weights.bin")).unwrap(),
            b"first-bytes"
        );
        // The stable name is not the hashed snapshot name.
        assert_ne!(stable, first.path);

        // A second publish moves the link while the path stays put.
        let second_source = temporary.path().join("second.bin");
        std::fs::write(&second_source, b"second-bytes").unwrap();
        let second = store
            .publish(
                identity("rev-two"),
                vec![DownloadedModelFile {
                    path: "weights.bin".into(),
                    source: second_source,
                    size: 12,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();
        assert_ne!(first.path, second.path, "a new revision is a new snapshot");

        let stable_again = store.stable_path("fixture").unwrap();
        assert_eq!(stable_again, stable, "the stable path must not move");
        assert_eq!(
            std::fs::read(stable_again.join("weights.bin")).unwrap(),
            b"second-bytes",
            "the stable path must resolve to the newest snapshot"
        );

        let snapshots = first.path.parent().unwrap();
        std::fs::create_dir(snapshots.join(".rollback-test")).unwrap();
        std::fs::create_dir(snapshots.join("incomplete")).unwrap();
        let entries = store.snapshots("fixture").unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .find(|entry| entry.snapshot == "incomplete")
            .unwrap()
            .manifest
            .is_err());
        assert_eq!(
            store.current_snapshot("fixture").unwrap().as_deref(),
            Some(second.snapshot_key())
        );
        assert!(store
            .remove_snapshot("fixture", second.snapshot_key())
            .is_err());
        assert!(store
            .remove_snapshot("fixture", first.snapshot_key())
            .unwrap());
        assert!(!store
            .remove_snapshot("fixture", first.snapshot_key())
            .unwrap());
        assert!(!first.path.exists());
        assert_eq!(
            std::fs::read(stable.join("weights.bin")).unwrap(),
            b"second-bytes"
        );
    }

    /// The link must not make CAS GC think an object is referenced twice, nor
    /// make it miss one. `gc_roots` walks with `follow_links(false)`, and this
    /// pins that: the object stays live while the model exists and is collected
    /// once it does not.
    #[test]
    fn the_stable_link_does_not_confuse_store_gc() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("weights.bin");
        std::fs::write(&source, b"gc-bytes").unwrap();
        let store = store(temporary.path());
        let installed = store
            .publish(
                SnapshotIdentity {
                    name: "fixture".into(),
                    provider: ProviderId::HuggingFace,
                    repository: "owner/repo".into(),
                    requested_revision: "main".into(),
                    revision: "rev".into(),
                    endpoint: "https://example.test".into(),
                    variant: None,
                    kind: None,
                    family: None,
                    derived_from: None,
                },
                vec![DownloadedModelFile {
                    path: "weights.bin".into(),
                    source,
                    size: 8,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();
        let hash = installed.manifest.files[0].cas_hash.clone();
        assert!(crate::store::dirlink::exists(
            &store.model_root("fixture").join(CURRENT_LINK)
        ));

        let models = store.dirs.models();
        let (removed, _) = store
            .cas
            .gc_roots(&[&store.dirs.installs, &models])
            .unwrap();
        assert_eq!(removed, 0, "the live model's object must survive GC");
        assert!(store.cas.object_path(&hash).is_file());

        // Removing the model takes the link with it and frees the object.
        assert!(store.remove("fixture").unwrap());
        let (removed, _) = store
            .cas
            .gc_roots(&[&store.dirs.installs, &models])
            .unwrap();
        assert_eq!(removed, 1, "the object must be collected once unreferenced");
    }

    /// `remove` must leave nothing link-shaped behind, and must not reach through
    /// the link to whatever it pointed at.
    ///
    /// The link points at a directory *outside* the model root on purpose: if
    /// teardown ever reached through it, that payload would vanish, and GC
    /// accounting would never reveal it.
    ///
    /// Honest scope: this pins the user-visible property, not one line of the
    /// implementation. `remove_dir_all` already unlinks rather than traversing, so
    /// this stays green if the explicit unlink in `remove` is deleted. It is a
    /// regression guard against that platform behaviour changing, or against a
    /// future teardown that walks the tree itself and does traverse.
    #[test]
    fn removing_a_model_unlinks_rather_than_reaching_through_the_link() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("weights.bin");
        std::fs::write(&source, b"bytes").unwrap();
        let store = store(temporary.path());
        store
            .publish(
                SnapshotIdentity {
                    name: "fixture".into(),
                    provider: ProviderId::HuggingFace,
                    repository: "owner/repo".into(),
                    requested_revision: "main".into(),
                    revision: "rev".into(),
                    endpoint: "https://example.test".into(),
                    variant: None,
                    kind: None,
                    family: None,
                    derived_from: None,
                },
                vec![DownloadedModelFile {
                    path: "weights.bin".into(),
                    source,
                    size: 5,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();

        // Re-point the stable link at a payload that lives outside the model
        // root, so "deleted through the link" and "unlinked" have visibly
        // different outcomes.
        let outside = temporary.path().join("outside-payload");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("precious.txt"), b"must survive").unwrap();
        let model_root = store.model_root("fixture");
        let link = model_root.join(CURRENT_LINK);
        crate::store::dirlink::retarget(&outside, &link).unwrap();
        assert!(
            link.join("precious.txt").is_file(),
            "link must read through"
        );

        assert!(store.remove("fixture").unwrap());

        assert!(!model_root.exists(), "the model root must be gone");
        assert!(
            !crate::store::dirlink::exists(&link),
            "no link may be left behind"
        );
        assert!(
            outside.join("precious.txt").is_file(),
            "teardown must not reach through the link to its target"
        );
    }

    #[test]
    fn file_selection_is_part_of_snapshot_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("first.bin");
        let second = temporary.path().join("second.bin");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();
        let store = store(temporary.path());
        let identity = SnapshotIdentity {
            name: "fixture".into(),
            provider: ProviderId::HuggingFace,
            repository: "owner/repo".into(),
            requested_revision: "main".into(),
            revision: "abc123".into(),
            endpoint: "https://example.test".into(),
            variant: None,
            kind: None,
            family: None,
            derived_from: None,
        };
        let first_snapshot = store
            .publish(
                identity.clone(),
                vec![DownloadedModelFile {
                    path: "first.bin".into(),
                    source: first,
                    size: 5,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();
        let second_snapshot = store
            .publish(
                identity,
                vec![DownloadedModelFile {
                    path: "second.bin".into(),
                    source: second,
                    size: 6,
                    sha256: None,
                    etag: None,
                }],
            )
            .unwrap();
        assert_ne!(first_snapshot.path, second_snapshot.path);
        assert!(second_snapshot.path.join("second.bin").is_file());
        assert!(!second_snapshot.path.join("first.bin").exists());
    }

    #[test]
    fn semantic_metadata_is_validated_and_part_of_snapshot_identity() {
        assert!(validate_model_metadata(Some("sdxl"), Some("hf:org/base@main")).is_ok());
        assert!(validate_model_metadata(Some(" sdxl"), None).is_err());
        assert!(validate_model_metadata(None, Some("base\nmodel")).is_err());

        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("weights.safetensors");
        std::fs::write(&source, b"same weights").unwrap();
        let store = store(temporary.path());
        let file = || DownloadedModelFile {
            path: "loras/weights.safetensors".into(),
            source: source.clone(),
            size: 12,
            sha256: None,
            etag: None,
        };
        let identity = SnapshotIdentity {
            name: "fixture".into(),
            provider: ProviderId::HuggingFace,
            repository: "owner/repo".into(),
            requested_revision: "main".into(),
            revision: "abc123".into(),
            endpoint: "https://example.test".into(),
            variant: None,
            kind: Some(ModelKind::Lora),
            family: Some("sdxl".into()),
            derived_from: Some("hf:org/base@main".into()),
        };
        let first = store.publish(identity.clone(), vec![file()]).unwrap();
        let mut changed = identity;
        changed.family = Some("flux".into());
        let second = store.publish(changed, vec![file()]).unwrap();
        assert_ne!(first.path, second.path);
        assert_eq!(second.manifest.kind, Some(ModelKind::Lora));
        assert_eq!(second.manifest.family.as_deref(), Some("flux"));
        assert_eq!(
            second.manifest.derived_from.as_deref(),
            Some("hf:org/base@main")
        );
    }
}
