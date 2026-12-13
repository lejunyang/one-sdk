//! Deep verification: does the environment on disk still match what was
//! installed?
//!
//! Freshness (`state.rs`) answers a different question -- "have the inputs
//! changed" -- and cannot see that an external tool replaced half of
//! `site-packages`. mise documents the same limitation for its own hash model.
//! AGENTS.md puts it more bluntly: a command that exited 0 and a hash that did
//! not change are not evidence the environment is right.
//!
//! Every predicate here was chosen by measurement, not by plausibility. The
//! candidates in the original design (`pyvenv.cfg` creator, "key package
//! metadata present") were tested against real tampering and **noticed
//! nothing**: deleting a file inside an installed package and rewriting a file's
//! contents both left them perfectly happy. They describe how the environment
//! was created, while tampering changes what is in it -- the exact shape of
//! AGENTS.md's "assertion detached from the mechanism under test". They were
//! dropped rather than kept as decoration.
//!
//! What survived is the receipt the package manager itself writes:
//!
//! * Python: `dist-info/RECORD`, which carries a per-file size and sha256
//!   (measured: 14 of idna 3.10's 15 lines).
//! * Node (npm): `node_modules/.package-lock.json`, which carries a per-package
//!   `version` and `integrity`.
//! * Node (pnpm): the store's package index, which carries a per-file
//!   `integrity` (sha512), `size` and `mode` -- finer than npm's per-package
//!   record, and on par with Python's RECORD.
//!
//! osdk reads those rather than keeping a second dependency graph of its own.
//!
//! pnpm's `node_modules/.modules.yaml` locates the store. The package IDs and
//! tarball integrities in `pnpm-lock.yaml` address the store's per-file receipts.
//! pnpm 9 stores them under `v3/files/` and pnpm 10 under `v10/index/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// One thing that is wrong with an installed environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Project paths are relative and `/`-normalized. A pnpm store index path
    /// starts with the `.modules.yaml` `storeDir` text as written and appends
    /// segments with the host's `Path`, so it can mix `/` and `\` and is not
    /// guaranteed to be a host-native absolute path.
    pub path: String,
    pub kind: FindingKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingKind {
    /// The receipt lists it; it is not on disk.
    Missing,
    /// On disk but a different size than the receipt recorded.
    SizeMismatch { recorded: u64, actual: u64 },
    /// On disk but a different version than the receipt recorded.
    VersionMismatch { recorded: String, actual: String },
    /// On disk but a different digest than recorded.
    DigestMismatch {
        algorithm: &'static str,
        recorded: String,
        actual: String,
    },
    /// The receipt itself is absent, so nothing can be verified.
    ReceiptMissing,
    /// The expected pnpm index could not be opened or decoded.
    PnpmIndexUnreadable {
        store_version: &'static str,
        reason: String,
    },
    /// A workspace link resolves somewhere other than the target the lock
    /// recorded.
    LinkTargetMismatch { recorded: String, actual: String },
}

impl Finding {
    pub fn describe(&self) -> String {
        match &self.kind {
            FindingKind::Missing => format!("{} is missing", self.path),
            FindingKind::SizeMismatch { recorded, actual } => format!(
                "{} is {actual} bytes but was installed as {recorded}",
                self.path
            ),
            FindingKind::VersionMismatch { recorded, actual } => format!(
                "{} is version {actual} but was installed as {recorded}",
                self.path
            ),
            FindingKind::DigestMismatch {
                algorithm,
                recorded,
                actual,
            } => {
                let prefix = format!("{algorithm}-");
                let actual = actual.strip_prefix(&prefix).unwrap_or(actual);
                let recorded = recorded.strip_prefix(&prefix).unwrap_or(recorded);
                format!(
                    "{} has changed since it was installed ({algorithm} {actual:.12}, recorded {recorded:.12})",
                    self.path
                )
            }
            FindingKind::ReceiptMissing => {
                format!("{} has no install receipt to verify against", self.path)
            }
            FindingKind::PnpmIndexUnreadable {
                store_version,
                reason,
            } => format!(
                "cannot read pnpm {store_version} store index {}: {reason}",
                self.path
            ),
            FindingKind::LinkTargetMismatch { recorded, actual } => format!(
                "{} resolves to {actual} but was locked to {recorded}",
                self.path
            ),
        }
    }
}

/// Result of verifying one provider's environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// How many entries the receipt described. Reported so "0 problems" can be
    /// told apart from "nothing was checked" -- a verification that examined
    /// nothing is not a pass.
    pub checked: usize,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Verify a Node environment against whichever receipt the installer left.
///
/// npm and pnpm write completely different things, so the layout on disk decides
/// which reader runs. yarn is not covered: Berry's PnP keeps dependencies in a
/// single zip-backed store with no per-package tree to compare against, so it
/// stays `ReceiptMissing` rather than getting a predicate that would pass
/// regardless.
///
/// "Could not check" must never look like "checked and fine", which is why every
/// unreadable receipt produces a finding instead of an empty report.
pub fn verify_node(project_root: &Path) -> Result<Report> {
    // pnpm first, because a project can contain both a stale `.package-lock.json`
    // from an earlier npm install and a live `.pnpm` tree. The virtual store is
    // what the current install actually uses.
    if project_root.join("node_modules").join(".pnpm").is_dir() {
        return verify_pnpm(project_root);
    }
    verify_npm(project_root)
}

/// Verify a pnpm environment against the store's per-file index.
///
/// Walks `node_modules/.pnpm/<name>@<version>/node_modules/<name>`, which is the
/// real directory the top-level links point at, and compares every file the store
/// recorded. See the module docs for the measured layout this relies on.
fn verify_pnpm(project_root: &Path) -> Result<Report> {
    let Some(store) = pnpm_store_dir(project_root)? else {
        return Ok(receipt_missing("node_modules/.modules.yaml"));
    };
    // The manifest may have been written on another platform, so its separators
    // are data, not a host path. Splitting the raw string keeps a Windows store
    // readable from Linux instead of reporting an unsupported layout.
    let Some(layout) = PnpmStoreLayout::from_store_dir(&store) else {
        return Err(Error::config(format!(
            "unsupported pnpm store layout at {store} (expected v3 or v10)"
        )));
    };
    // Index paths are still built from the manifest's own path so diagnostics
    // show where pnpm actually put the store.
    let store = Path::new(&store);
    let lock = project_root.join("pnpm-lock.yaml");
    let lock_text = match std::fs::read_to_string(&lock) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(receipt_missing("pnpm-lock.yaml"));
        }
        Err(error) => return Err(Error::io(&lock, error)),
    };
    let integrities = pnpm_lock_integrities(&lock_text);
    if integrities.is_empty() {
        return Ok(receipt_missing("pnpm-lock.yaml"));
    }

    let virtual_store = project_root.join("node_modules").join(".pnpm");
    let mut report = Report::default();

    for entry in std::fs::read_dir(&virtual_store)
        .map_err(|error| Error::io(&virtual_store, error))?
        .flatten()
    {
        let dir_name = entry.file_name().to_string_lossy().to_string();
        // `node_modules` and `lock.yaml` sit alongside the package directories.
        if dir_name == "node_modules" || !entry.path().is_dir() {
            continue;
        }
        // The virtual store encodes the slash in scoped registry IDs as '+'.
        let scoped_id;
        let package_id = if dir_name.starts_with('@') {
            scoped_id = dir_name.replacen('+', "/", 1);
            &scoped_id
        } else {
            &dir_name
        };
        let Some(integrity) = integrities.get(package_id) else {
            // A directory with no lockfile entry cannot be addressed in the
            // store. Skipping it silently would hide a real inconsistency, but
            // reporting it as tampering would be wrong too -- peer-dependency
            // suffixes legitimately produce names the lock spells differently.
            continue;
        };
        let Some(index_path) = layout.index_path(store, package_id, integrity) else {
            continue;
        };
        let index = std::fs::read_to_string(&index_path)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                serde_json::from_str::<PnpmIndex>(&text).map_err(|error| error.to_string())
            });
        let index = match index {
            Ok(index) => index,
            Err(reason) => {
                report.findings.push(Finding {
                    path: index_path.display().to_string(),
                    kind: FindingKind::PnpmIndexUnreadable {
                        store_version: layout.version(),
                        reason,
                    },
                });
                continue;
            }
        };

        let package = index.name.as_deref().unwrap_or(&dir_name);
        let root = virtual_store
            .join(&dir_name)
            .join("node_modules")
            .join(to_native(package));

        for (relative, meta) in &index.files {
            report.checked += 1;
            // `relative` comes out of the store index, written by pnpm on some
            // machine, so it is a foreign path string: always `/`-separated and
            // converted rather than parsed with `Path`.
            let path = root.join(to_native(relative));
            let shown = normalize(&format!(
                "node_modules/.pnpm/{dir_name}/node_modules/{package}/{relative}"
            ));
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    report.findings.push(Finding {
                        path: shown,
                        kind: FindingKind::Missing,
                    });
                    continue;
                }
                Err(error) => return Err(Error::io(&path, error)),
            };
            if let Some(recorded) = meta.size {
                if recorded != bytes.len() as u64 {
                    report.findings.push(Finding {
                        path: shown,
                        kind: FindingKind::SizeMismatch {
                            recorded,
                            actual: bytes.len() as u64,
                        },
                    });
                    // Size already proves it differs; hashing adds nothing.
                    continue;
                }
            }
            let actual = sha512_integrity(&bytes);
            if actual != meta.integrity {
                report.findings.push(Finding {
                    path: shown,
                    kind: FindingKind::DigestMismatch {
                        algorithm: "sha512",
                        recorded: meta.integrity.clone(),
                        actual,
                    },
                });
            }
        }
    }

    if report.checked == 0 && report.is_clean() {
        // Nothing was comparable. Reporting zero problems here would be the
        // vacuous pass this whole module exists to avoid.
        return Ok(receipt_missing("pnpm store index"));
    }
    Ok(report)
}

/// `storeDir` from pnpm's YAML or JSON modules manifest.
///
/// Kept as the manifest's raw string: a path written on Windows must not be
/// parsed with the host's separator rules.
fn pnpm_store_dir(project_root: &Path) -> Result<Option<String>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ModulesManifest {
        store_dir: Option<String>,
    }

    let modules = project_root.join("node_modules").join(".modules.yaml");
    let text = match std::fs::read_to_string(&modules) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(&modules, error)),
    };
    let manifest: ModulesManifest = serde_yaml::from_str(&text)
        .map_err(|error| Error::config(format!("{}: {error}", modules.display())))?;
    Ok(manifest.store_dir.filter(|path| !path.is_empty()))
}

/// Map `<name>@<version>` directory names to the tarball integrity from the lock.
///
/// Reads the `packages:` keys and their one-line `resolution: {integrity: ...}`.
fn pnpm_lock_integrities(lock_text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut in_packages = false;
    let mut current: Option<String> = None;
    for line in lock_text.lines() {
        if line.starts_with("packages:") {
            in_packages = true;
            continue;
        }
        // Any other top-level key ends the section.
        if in_packages && !line.starts_with(' ') && !line.trim().is_empty() {
            break;
        }
        if !in_packages {
            continue;
        }
        let trimmed = line.trim();
        if let Some(key) = trimmed.strip_suffix(':') {
            if !key.is_empty() && !key.starts_with('#') {
                current = Some(key.trim_matches('\'').trim_matches('"').to_string());
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("resolution:") {
            if let (Some(name), Some(integrity)) = (current.as_ref(), extract_integrity(rest)) {
                out.insert(name.clone(), integrity);
            }
        }
    }
    out
}

/// Pull `sha512-...` out of `{integrity: sha512-..., tarball: ...}`.
fn extract_integrity(value: &str) -> Option<String> {
    let start = value.find("integrity:")? + "integrity:".len();
    let rest = value[start..].trim_start();
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    let integrity = rest[..end].trim();
    (!integrity.is_empty()).then(|| integrity.to_string())
}

#[derive(serde::Deserialize)]
struct PnpmIndex {
    name: Option<String>,
    files: BTreeMap<String, PnpmIndexFile>,
}

#[derive(serde::Deserialize)]
struct PnpmIndexFile {
    #[serde(deserialize_with = "deserialize_pnpm_sha512")]
    integrity: String,
    size: Option<u64>,
}

fn deserialize_pnpm_sha512<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    let integrity = <String as serde::Deserialize>::deserialize(deserializer)?;
    decode_pnpm_sha512(&integrity)
        .ok_or_else(|| serde::de::Error::custom("expected a valid sha512 integrity digest"))?;
    Ok(integrity)
}

fn decode_pnpm_sha512(integrity: &str) -> Option<[u8; 64]> {
    use base64::Engine as _;

    let encoded = integrity.strip_prefix("sha512-")?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?
        .try_into()
        .ok()
}

#[derive(Clone, Copy)]
enum PnpmStoreLayout {
    V3,
    V10,
}

impl PnpmStoreLayout {
    /// Pick the layout from the last segment of the manifest's raw `storeDir`.
    ///
    /// Both separators are accepted on every platform because the store path may
    /// have been written by pnpm on another OS (a Windows store read from WSL,
    /// for example).
    fn from_store_dir(store_dir: &str) -> Option<Self> {
        match store_dir.rsplit(['/', '\\']).find(|part| !part.is_empty()) {
            Some("v3") => Some(Self::V3),
            Some("v10") => Some(Self::V10),
            _ => None,
        }
    }

    fn version(self) -> &'static str {
        match self {
            Self::V3 => "v3",
            Self::V10 => "v10",
        }
    }

    fn index_path(self, store: &Path, package_id: &str, integrity: &str) -> Option<PathBuf> {
        let raw = decode_pnpm_sha512(integrity)?;

        match self {
            Self::V3 => {
                let hex = hex::encode(raw);
                let (prefix, rest) = hex.split_at(2);
                Some(
                    store
                        .join("files")
                        .join(prefix)
                        .join(format!("{rest}-index.json")),
                )
            }
            Self::V10 => {
                // pnpm 10 keeps the first 32 bytes and adds the escaped package ID.
                let hex = hex::encode(&raw[..32]);
                let (prefix, rest) = hex.split_at(2);
                let package_id =
                    package_id.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "+");
                Some(
                    store
                        .join("index")
                        .join(prefix)
                        .join(format!("{rest}-{package_id}.json")),
                )
            }
        }
    }
}

/// Render bytes the way pnpm's index records them.
fn sha512_integrity(bytes: &[u8]) -> String {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha512};

    let digest = Sha512::digest(bytes);
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

fn receipt_missing(path: &str) -> Report {
    Report {
        checked: 0,
        findings: vec![Finding {
            path: path.into(),
            kind: FindingKind::ReceiptMissing,
        }],
    }
}

/// Verify an npm environment against `node_modules/.package-lock.json`.
///
/// That file is npm's own record of what it placed where, so it stays correct
/// without osdk maintaining a parallel graph.
fn verify_npm(project_root: &Path) -> Result<Report> {
    let receipt = project_root.join("node_modules").join(".package-lock.json");
    let text = match std::fs::read_to_string(&receipt) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Report {
                checked: 0,
                findings: vec![Finding {
                    path: "node_modules/.package-lock.json".into(),
                    kind: FindingKind::ReceiptMissing,
                }],
            })
        }
        Err(error) => return Err(Error::io(&receipt, error)),
    };

    let parsed: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::config(format!("{}: {error}", receipt.display())))?;
    let packages = match parsed
        .get("packages")
        .and_then(serde_json::Value::as_object)
    {
        Some(packages) => packages,
        None => {
            return Ok(Report {
                checked: 0,
                findings: vec![Finding {
                    path: "node_modules/.package-lock.json".into(),
                    kind: FindingKind::ReceiptMissing,
                }],
            })
        }
    };

    let mut report = Report::default();
    for (relative, entry) in packages {
        // The root project is keyed by the empty string; it is not an installed
        // dependency.
        if relative.is_empty() {
            continue;
        }
        report.checked += 1;
        if let Some(finding) = check_npm_entry(project_root, relative, entry)? {
            report.findings.push(finding);
        }
    }
    Ok(report)
}

/// Check one receipt/lock entry against the package directory on disk.
///
/// Shared by the whole-tree [`verify_npm`] and the member check: both need the
/// same path/version predicate, and a second copy would be the one that rots.
/// `relative` is a `/`-separated lock key, so it is converted rather than
/// parsed. A `link` entry (a workspace member) has no `version`; its target
/// directory is the artifact, so the link on disk must resolve to it.
fn check_npm_entry(
    project_root: &Path,
    relative: &str,
    entry: &serde_json::Value,
) -> Result<Option<Finding>> {
    let directory = project_root.join(to_native(relative));
    if !directory.is_dir() {
        return Ok(Some(Finding {
            path: normalize(relative),
            kind: FindingKind::Missing,
        }));
    }
    if entry.get("link").and_then(serde_json::Value::as_bool) == Some(true) {
        // A link is installed as a symlink/junction to the workspace package.
        // `is_dir` above follows it, so a broken link already reports Missing.
        // The recorded target must exist, and the link must resolve to it: one
        // repointed at another member is still a directory whose recorded
        // target exists, so only the destination tells it apart. Canonicalizing
        // follows symlinks and junctions alike, so the comparison does not
        // depend on which one npm created or on how the link spells its target.
        if let Some(target) = entry.get("resolved").and_then(serde_json::Value::as_str) {
            let expected = project_root.join(to_native(target));
            if !expected.is_dir() {
                return Ok(Some(Finding {
                    path: normalize(relative),
                    kind: FindingKind::Missing,
                }));
            }
            let expected = canonicalize(&expected)?;
            let actual = canonicalize(&directory)?;
            if actual != expected {
                let root = canonicalize(project_root)?;
                return Ok(Some(Finding {
                    path: normalize(relative),
                    kind: FindingKind::LinkTargetMismatch {
                        recorded: normalize(target),
                        actual: relative_to(&actual, &root),
                    },
                }));
            }
        }
        return Ok(None);
    }
    let Some(recorded) = entry.get("version").and_then(serde_json::Value::as_str) else {
        return Ok(None);
    };
    let manifest = directory.join("package.json");
    let Ok(manifest_text) = std::fs::read_to_string(&manifest) else {
        return Ok(Some(Finding {
            path: normalize(&format!("{relative}/package.json")),
            kind: FindingKind::Missing,
        }));
    };
    let installed: serde_json::Value = serde_json::from_str(&manifest_text)
        .map_err(|error| Error::config(format!("{}: {error}", manifest.display())))?;
    let actual = installed
        .get("version")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if actual != recorded {
        return Ok(Some(Finding {
            path: normalize(relative),
            kind: FindingKind::VersionMismatch {
                recorded: recorded.to_string(),
                actual: actual.to_string(),
            },
        }));
    }
    Ok(None)
}

/// Check a workspace member's declared dependencies against the shared tree.
///
/// [`verify_npm`] reads the receipt, which only lists what the last install put
/// down. When the freshness cache is gone -- a moved checkout, a pruned cache --
/// that cannot prove a member's packages are present: an earlier install of a
/// sibling may have replaced them, and the receipt then describes the sibling.
///
/// `native_lock` is the *current* workspace lock the CLI resolved for this
/// member. It says where npm should have put each dependency: Node resolves a
/// name from the member directory upward, so the expected install key is the
/// first `<dir>/node_modules/<name>` present in the lock. Requiring that exact
/// key -- not any same-named directory -- is what tells two members that depend
/// on different versions of the same package apart: a nested
/// `packages/z-one/node_modules/shared` is not satisfied by a hoisted
/// `node_modules/shared` that holds the sibling's version.
///
/// The chain checked for each dependency is lock key -> receipt entry at that
/// key -> package on disk, reusing [`check_npm_entry`] for the last step. For a
/// package the receipt must carry the lock's version; for a workspace link,
/// which has none, it must carry the lock's target.
/// `omit_dev` mirrors the npm setting that leaves `devDependencies` out of the
/// tree on purpose.
pub fn verify_npm_member_dependencies(
    member_root: &Path,
    owner_root: &Path,
    native_lock: Option<&Path>,
    omit_dev: bool,
) -> Result<Report> {
    let manifest = member_root.join("package.json");
    let text = match std::fs::read_to_string(&manifest) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Report::default()),
        Err(error) => return Err(Error::io(&manifest, error)),
    };
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::config(format!("{}: {error}", manifest.display())))?;

    let mut expected: Vec<String> = Vec::new();
    let mut sections = vec!["dependencies"];
    if !omit_dev {
        sections.push("devDependencies");
    }
    for section in sections {
        if let Some(deps) = parsed.get(section).and_then(serde_json::Value::as_object) {
            for name in deps.keys() {
                if !expected.iter().any(|existing| existing == name) {
                    expected.push(name.clone());
                }
            }
        }
    }
    if expected.is_empty() {
        return Ok(Report::default());
    }
    expected.sort();

    // Without the current lock there is no install location to check against.
    // Say so rather than falling back to "a same-named directory exists", which
    // is the vacuous pass this check exists to remove.
    let Some(native_lock) = native_lock else {
        return Ok(receipt_missing("package-lock.json"));
    };
    let lock_text = match std::fs::read_to_string(native_lock) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(receipt_missing(&normalize(&native_lock.to_string_lossy())));
        }
        Err(error) => return Err(Error::io(native_lock, error)),
    };
    let lock: serde_json::Value = serde_json::from_str(&lock_text)
        .map_err(|error| Error::config(format!("{}: {error}", native_lock.display())))?;
    let Some(lock_packages) = lock.get("packages").and_then(serde_json::Value::as_object) else {
        return Ok(receipt_missing(&normalize(&native_lock.to_string_lossy())));
    };

    // The receipt is npm's own record of the last install. Absent, `verify_npm`
    // already reports it; here every expected key then fails to match.
    let receipt = owner_root.join("node_modules").join(".package-lock.json");
    let receipt_packages: BTreeMap<String, serde_json::Value> =
        match std::fs::read_to_string(&receipt) {
            Ok(text) => {
                let parsed: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|error| Error::config(format!("{}: {error}", receipt.display())))?;
                parsed
                    .get("packages")
                    .and_then(serde_json::Value::as_object)
                    .map(|packages| {
                        packages
                            .iter()
                            .map(|(key, entry)| (key.clone(), entry.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(Error::io(&receipt, error)),
        };

    let member_relative = relative_between(owner_root, member_root);
    let mut report = Report::default();
    for name in expected {
        report.checked += 1;
        let Some(key) = resolve_npm_install_key(lock_packages, &member_relative, &name) else {
            // The current lock does not place this dependency anywhere the
            // member could resolve it. Name the hoisted location as the
            // expected one; there is no lock key to quote.
            report.findings.push(Finding {
                path: format!("node_modules/{name}"),
                kind: FindingKind::Missing,
            });
            continue;
        };
        let lock_entry = &lock_packages[&key];
        let Some(receipt_entry) = receipt_packages.get(&key) else {
            // The last install did not put this member's copy down; a sibling
            // install replaced the shared tree.
            report.findings.push(Finding {
                path: key,
                kind: FindingKind::Missing,
            });
            continue;
        };
        // The receipt is what was installed; the lock is what should be.
        if lock_entry.get("link").and_then(serde_json::Value::as_bool) == Some(true) {
            // A workspace link has no version to compare. Its target is the
            // record instead: the last install must have linked the same member
            // the current lock names.
            let locked = lock_entry
                .get("resolved")
                .and_then(serde_json::Value::as_str);
            let installed = (receipt_entry
                .get("link")
                .and_then(serde_json::Value::as_bool)
                == Some(true))
            .then(|| {
                receipt_entry
                    .get("resolved")
                    .and_then(serde_json::Value::as_str)
            })
            .flatten();
            match installed {
                Some(installed) if Some(installed) == locked => {}
                Some(installed) => {
                    report.findings.push(Finding {
                        path: key,
                        kind: FindingKind::LinkTargetMismatch {
                            recorded: locked.unwrap_or_default().to_string(),
                            actual: installed.to_string(),
                        },
                    });
                    continue;
                }
                // The last install put something other than a link here, so the
                // member's link is not installed.
                None => {
                    report.findings.push(Finding {
                        path: key,
                        kind: FindingKind::Missing,
                    });
                    continue;
                }
            }
        } else {
            // A different version means the shared tree came from another lock.
            let locked = lock_entry
                .get("version")
                .and_then(serde_json::Value::as_str);
            let installed = receipt_entry
                .get("version")
                .and_then(serde_json::Value::as_str);
            if let (Some(locked), Some(installed)) = (locked, installed) {
                if locked != installed {
                    report.findings.push(Finding {
                        path: key,
                        kind: FindingKind::VersionMismatch {
                            recorded: locked.to_string(),
                            actual: installed.to_string(),
                        },
                    });
                    continue;
                }
            }
        }
        // The lock entry is the one to check the disk against: it says where the
        // dependency should resolve, and the comparison above has already
        // required the receipt to agree with it.
        if let Some(finding) = check_npm_entry(owner_root, &key, lock_entry)? {
            report.findings.push(finding);
        }
    }
    Ok(report)
}

fn canonicalize(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|error| Error::io(path, error))
}

/// A canonical path, relative to `base` when it lies inside it.
///
/// Both arguments are canonical paths from this machine, so `Path` is safe here.
/// The result is `/`-separated so the finding reads the same on every platform.
fn relative_to(path: &Path, base: &Path) -> String {
    let shown = path.strip_prefix(base).unwrap_or(path);
    normalize(&shown.to_string_lossy())
}

/// The member's directory relative to the ownership root, `/`-separated.
///
/// Both paths come from this machine (the CLI canonicalizes them), so `Path`
/// components are safe here. The result feeds npm lock keys, which are always
/// `/`-separated.
fn relative_between(owner_root: &Path, member_root: &Path) -> String {
    member_root
        .strip_prefix(owner_root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// The lock key Node would resolve `name` to from inside the member directory.
///
/// Node walks `<dir>/node_modules` for the member and each ancestor up to the
/// ownership root. The first of those keys present in the lock is where npm
/// placed the copy this member loads.
fn resolve_npm_install_key(
    packages: &serde_json::Map<String, serde_json::Value>,
    member_relative: &str,
    name: &str,
) -> Option<String> {
    let mut base = member_relative;
    loop {
        let key = if base.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{base}/node_modules/{name}")
        };
        if packages.contains_key(&key) {
            return Some(key);
        }
        if base.is_empty() {
            return None;
        }
        base = match base.rfind('/') {
            Some(index) => &base[..index],
            None => "",
        };
    }
}

/// Verify a Python environment against every `dist-info/RECORD` in it.
///
/// RECORD lines are `path,hash,size`. Size is compared rather than the hash
/// because it catches the same tampering (measured: appending one line to
/// `idna/core.py` changed 13239 to 13251) at a fraction of the cost, and a
/// verification nobody runs because it is slow protects nothing. The hash stays
/// available for a future `--verify --deep` if that trade-off ever needs
/// revisiting.
pub fn verify_python(project_root: &Path, venv: Option<&str>) -> Result<Report> {
    let venv = venv.unwrap_or(".venv");
    let root = project_root.join(to_native(venv));
    let site_packages = match find_site_packages(&root)? {
        Some(path) => path,
        None => {
            return Ok(Report {
                checked: 0,
                findings: vec![Finding {
                    path: normalize(venv),
                    kind: FindingKind::ReceiptMissing,
                }],
            });
        }
    };

    let mut report = Report::default();
    let mut saw_dist_info = false;
    for entry in std::fs::read_dir(&site_packages).map_err(|e| Error::io(&site_packages, e))? {
        let entry = entry.map_err(|e| Error::io(&site_packages, e))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.ends_with(".dist-info") {
            continue;
        }
        saw_dist_info = true;
        let record = entry.path().join("RECORD");
        let Ok(text) = std::fs::read_to_string(&record) else {
            report.findings.push(Finding {
                path: normalize(&format!("{name}/RECORD")),
                kind: FindingKind::ReceiptMissing,
            });
            continue;
        };
        for line in text.lines() {
            let mut fields = line.split(',');
            let Some(relative) = fields.next() else {
                continue;
            };
            if relative.is_empty() {
                continue;
            }
            let _hash = fields.next();
            // RECORD leaves size empty for its own entry, and for anything whose
            // size is not meaningful. No size means nothing to compare, not a
            // failure.
            let Some(size) = fields.next().filter(|size| !size.is_empty()) else {
                continue;
            };
            let Ok(recorded) = size.parse::<u64>() else {
                continue;
            };
            report.checked += 1;
            let file = site_packages.join(to_native(relative));
            match std::fs::metadata(&file) {
                Ok(metadata) => {
                    if metadata.len() != recorded {
                        report.findings.push(Finding {
                            path: normalize(relative),
                            kind: FindingKind::SizeMismatch {
                                recorded,
                                actual: metadata.len(),
                            },
                        });
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    report.findings.push(Finding {
                        path: normalize(relative),
                        kind: FindingKind::Missing,
                    });
                }
                Err(error) => return Err(Error::io(&file, error)),
            }
        }
    }
    if !saw_dist_info {
        report.findings.push(Finding {
            path: normalize(venv),
            kind: FindingKind::ReceiptMissing,
        });
    }
    Ok(report)
}

/// L1: is the native lockfile still the one that was installed from?
///
/// Cheap, and it catches a drift freshness cannot: the lock is untouched (so the
/// sources hash matches) but the environment was rebuilt by something else, or
/// the lock was swapped while its recorded digest was not. Comparing against the
/// digest in osdk.lock is what makes that visible.
pub fn verify_native_lock(
    project_root: &Path,
    relative_path: &str,
    recorded_sha256: &str,
) -> Result<Option<Finding>> {
    let path = resolve_native_lock_path(project_root, relative_path);
    verify_native_lock_at(&path, relative_path, recorded_sha256)
}

/// L1 against an already resolved lock path.
///
/// Split from [`verify_native_lock`] so a caller that knows the *current*
/// effective lock -- such as an npm workspace member re-anchoring an old
/// absolute record -- can verify that file while still reporting the recorded
/// spelling. `display` is what the finding names; it does not have to be the
/// path that was read.
pub fn verify_native_lock_at(
    path: &Path,
    display: &str,
    recorded_sha256: &str,
) -> Result<Option<Finding>> {
    if !path.is_file() {
        return Ok(Some(Finding {
            path: normalize(display),
            kind: FindingKind::Missing,
        }));
    }
    let actual = super::file_sha256(path)?;
    if !actual.eq_ignore_ascii_case(recorded_sha256) {
        return Ok(Some(Finding {
            path: normalize(display),
            kind: FindingKind::DigestMismatch {
                algorithm: "sha256",
                recorded: recorded_sha256.to_string(),
                actual,
            },
        }));
    }
    Ok(None)
}

/// Resolve the native lock path recorded in `osdk.lock`.
///
/// The writer stores a path relative to the lock when the lock sits beside it,
/// and a `/`-normalized absolute path otherwise. The absolute case is real: an
/// npm workspace member takes the root `package-lock.json` outside its own
/// directory, so the lock records that root. Absolute paths must be used as-is --
/// `to_native` drops the leading separator, and joining the result onto the
/// project root then reports a present lock as missing.
pub fn resolve_native_lock_path(project_root: &Path, recorded: &str) -> PathBuf {
    if is_absolute_recorded_path(recorded) {
        let native = recorded.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
        PathBuf::from(native)
    } else {
        project_root.join(to_native(recorded))
    }
}

/// Whether a `/`-normalized recorded path is absolute on either platform.
///
/// Deliberately not host-gated: a lockfile written on one platform can be read
/// on the other, and the shape -- a leading separator, a drive letter, or a UNC
/// prefix -- decides without relying on the host's `Path::is_absolute`.
pub fn is_absolute_recorded_path(recorded: &str) -> bool {
    let bytes = recorded.as_bytes();
    recorded.starts_with('/')
        || recorded.starts_with('\\')
        || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
}

/// Locate `site-packages` under a virtual environment.
///
/// Windows puts it at `Lib/site-packages`; Unix at `lib/pythonX.Y/site-packages`
/// with the version in the path. Both are probed on every platform rather than
/// behind `#[cfg]`: a project directory can be inspected from either side (a
/// shared checkout, a container mount), and gating would declare the other half
/// never verified.
fn find_site_packages(venv: &Path) -> Result<Option<PathBuf>> {
    let windows = venv.join("Lib").join("site-packages");
    if windows.is_dir() {
        return Ok(Some(windows));
    }
    let lib = venv.join("lib");
    if lib.is_dir() {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(&lib).map_err(|e| Error::io(&lib, e))? {
            let entry = entry.map_err(|e| Error::io(&lib, e))?;
            let candidate = entry.path().join("site-packages");
            if candidate.is_dir() {
                candidates.push(candidate);
            }
        }
        // Sorted so the choice is deterministic when several interpreters left a
        // directory behind, instead of depending on readdir order.
        candidates.sort();
        if let Some(found) = candidates.into_iter().next() {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// A receipt's relative path is `/`-separated regardless of the platform that
/// wrote it, so it is converted rather than used as-is.
fn to_native(relative: &str) -> PathBuf {
    let mut path = PathBuf::new();
    for segment in relative.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        path.push(segment);
    }
    path
}

/// Normalize a path for reporting, so a message does not change shape by
/// platform.
fn normalize(value: &str) -> String {
    value.replace('\\', "/")
}

/// All providers' verification reports for one project.
pub type Reports = BTreeMap<String, Report>;

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// A deleted file inside an installed package is found.
    ///
    /// This is the case that eliminated the design's original predicates: with
    /// `idna/idnadata.py` removed, `pyvenv.cfg` and the presence of the
    /// `dist-info` directory were both still perfectly satisfied. Only the
    /// per-file receipt notices, so only the per-file receipt is used.
    #[test]
    fn a_deleted_file_inside_a_package_is_found() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let sp = root.join(".venv/Lib/site-packages");
        write(&sp.join("idna/core.py"), "x");
        write(
            &sp.join("idna-3.10.dist-info/RECORD"),
            "idna/core.py,sha256=aa,1\nidna/missing.py,sha256=bb,7\nidna-3.10.dist-info/RECORD,,\n",
        );

        let report = verify_python(root, None).unwrap();
        assert_eq!(report.checked, 2, "the sizeless RECORD line is not a check");
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "idna/missing.py".into(),
                kind: FindingKind::Missing
            }]
        );
        assert!(!report.is_clean());
    }

    /// Changed content is found, and a clean tree is reported clean.
    ///
    /// Both directions in one test so neither can drift. Without the clean half,
    /// a predicate that always reported a mismatch would pass the first half.
    #[test]
    fn changed_content_is_found_and_a_clean_tree_is_clean() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let sp = root.join(".venv/Lib/site-packages");
        write(&sp.join("idna/core.py"), "12345");
        write(
            &sp.join("idna-3.10.dist-info/RECORD"),
            "idna/core.py,sha256=aa,5\n",
        );
        assert!(verify_python(root, None).unwrap().is_clean());

        // Append a byte, as tampering would.
        std::fs::write(sp.join("idna/core.py"), "123456").unwrap();
        let report = verify_python(root, None).unwrap();
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "idna/core.py".into(),
                kind: FindingKind::SizeMismatch {
                    recorded: 5,
                    actual: 6
                }
            }]
        );
    }

    /// A missing receipt is reported, never treated as a pass.
    ///
    /// "Could not check" and "checked and fine" must not produce the same
    /// answer; `checked == 0` with no findings would be exactly the vacuous pass
    /// AGENTS.md warns about.
    #[test]
    fn a_missing_receipt_is_not_a_pass() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        let report = verify_python(root, None).unwrap();
        assert!(!report.is_clean(), "an absent venv cannot be verified");
        assert_eq!(report.checked, 0);
        assert!(matches!(
            report.findings[0].kind,
            FindingKind::ReceiptMissing
        ));

        let report = verify_node(root).unwrap();
        assert!(!report.is_clean());
        assert!(matches!(
            report.findings[0].kind,
            FindingKind::ReceiptMissing
        ));

        // A site-packages with no dist-info at all is also unverifiable rather
        // than clean.
        std::fs::create_dir_all(root.join(".venv/Lib/site-packages")).unwrap();
        let report = verify_python(root, None).unwrap();
        assert!(!report.is_clean());
    }

    /// Node: a deleted package directory and an in-place version swap are both
    /// found, and a clean tree passes.
    ///
    /// The version swap is the nastiest of the four measured tamperings: the
    /// directory is present, the file count is right, and only the recorded
    /// version disagrees.
    #[test]
    fn node_finds_a_deleted_package_and_a_swapped_version() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(
            &root.join("node_modules/.package-lock.json"),
            r#"{"packages":{"":{},"node_modules/is-odd":{"version":"3.0.1"},"node_modules/is-number":{"version":"6.0.0"}}}"#,
        );
        write(
            &root.join("node_modules/is-odd/package.json"),
            r#"{"name":"is-odd","version":"3.0.1"}"#,
        );
        write(
            &root.join("node_modules/is-number/package.json"),
            r#"{"name":"is-number","version":"6.0.0"}"#,
        );

        let report = verify_node(root).unwrap();
        assert_eq!(report.checked, 2, "the root entry is not a dependency");
        assert!(report.is_clean(), "{:?}", report.findings);

        std::fs::remove_dir_all(root.join("node_modules/is-number")).unwrap();
        let report = verify_node(root).unwrap();
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "node_modules/is-number".into(),
                kind: FindingKind::Missing
            }]
        );

        write(
            &root.join("node_modules/is-number/package.json"),
            r#"{"name":"is-number","version":"6.0.0"}"#,
        );
        std::fs::write(
            root.join("node_modules/is-odd/package.json"),
            r#"{"name":"is-odd","version":"9.9.9"}"#,
        )
        .unwrap();
        let report = verify_node(root).unwrap();
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "node_modules/is-odd".into(),
                kind: FindingKind::VersionMismatch {
                    recorded: "3.0.1".into(),
                    actual: "9.9.9".into()
                }
            }]
        );
    }

    /// Without cached scope evidence the receipt only describes the last
    /// install, so a member whose sibling replaced the tree must be judged by
    /// its own declared dependencies.
    #[test]
    fn a_member_without_cached_evidence_is_checked_against_its_own_dependencies() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("ws");
        let one = owner.join("packages/one");
        let two = owner.join("packages/two");
        write(
            &one.join("package.json"),
            r#"{"dependencies":{"is-odd":"3.0.1"}}"#,
        );
        write(
            &two.join("package.json"),
            r#"{"dependencies":{"left-pad":"1.3.0"}}"#,
        );
        // The shared tree holds only `two`'s dependency, as after `two` was
        // installed last.
        write(
            &owner.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/is-odd":{"version":"3.0.1"},"node_modules/left-pad":{"version":"1.3.0"}}}"#,
        );
        write(
            &owner.join("node_modules/.package-lock.json"),
            r#"{"packages":{"":{},"node_modules/left-pad":{"version":"1.3.0"}}}"#,
        );
        write(
            &owner.join("node_modules/left-pad/package.json"),
            r#"{"name":"left-pad","version":"1.3.0"}"#,
        );
        let lock = owner.join("package-lock.json");

        let report = verify_npm_member_dependencies(&two, &owner, Some(&lock), false).unwrap();
        assert!(report.is_clean(), "{:?}", report.findings);
        assert_eq!(report.checked, 1);

        let report = verify_npm_member_dependencies(&one, &owner, Some(&lock), false).unwrap();
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "node_modules/is-odd".into(),
                kind: FindingKind::Missing
            }]
        );

        // Present on disk but absent from the receipt is still not evidence
        // that this member's install put it there.
        write(
            &owner.join("node_modules/is-odd/package.json"),
            r#"{"name":"is-odd","version":"3.0.1"}"#,
        );
        let report = verify_npm_member_dependencies(&one, &owner, Some(&lock), false).unwrap();
        assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    }

    #[test]
    fn member_dev_dependencies_follow_the_omit_setting() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("ws");
        let one = owner.join("packages/one");
        write(
            &one.join("package.json"),
            r#"{"devDependencies":{"is-odd":"3.0.1"}}"#,
        );
        write(
            &owner.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/is-odd":{"version":"3.0.1"}}}"#,
        );
        write(
            &owner.join("node_modules/.package-lock.json"),
            r#"{"packages":{"":{}}}"#,
        );
        let lock = owner.join("package-lock.json");

        // Omitted on purpose: absence is expected, not a failure.
        let report = verify_npm_member_dependencies(&one, &owner, Some(&lock), true).unwrap();
        assert_eq!(report.checked, 0);
        assert!(report.is_clean(), "{:?}", report.findings);

        let report = verify_npm_member_dependencies(&one, &owner, Some(&lock), false).unwrap();
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "node_modules/is-odd".into(),
                kind: FindingKind::Missing
            }]
        );
    }

    #[test]
    fn a_nested_member_dependency_matches_its_receipt_entry() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("ws");
        let one = owner.join("packages/one");
        write(
            &one.join("package.json"),
            r#"{"dependencies":{"nested":"1.0.0"}}"#,
        );
        write(
            &owner.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{},"packages/one/node_modules/nested":{"version":"1.0.0"}}}"#,
        );
        write(
            &owner.join("node_modules/.package-lock.json"),
            r#"{"packages":{"":{},"packages/one/node_modules/nested":{"version":"1.0.0"}}}"#,
        );
        write(
            &one.join("node_modules/nested/package.json"),
            r#"{"name":"nested","version":"1.0.0"}"#,
        );
        let lock = owner.join("package-lock.json");

        let report = verify_npm_member_dependencies(&one, &owner, Some(&lock), false).unwrap();
        assert!(report.is_clean(), "{:?}", report.findings);
        assert_eq!(report.checked, 1);
    }

    /// Two members can depend on the same name at different versions. The lock
    /// keeps a separate copy for the nested member; a hoisted sibling copy at
    /// the root is not that member's dependency, and the receipt after the
    /// sibling installed no longer lists the nested one.
    #[test]
    fn same_named_dependencies_resolve_to_their_own_lock_keys() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("ws");
        let a_two = owner.join("packages/a-two");
        let z_one = owner.join("packages/z-one");
        write(
            &a_two.join("package.json"),
            r#"{"dependencies":{"shared":"1.0.0"}}"#,
        );
        write(
            &z_one.join("package.json"),
            r#"{"dependencies":{"shared":"2.0.0"}}"#,
        );
        write(
            &owner.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/shared":{"version":"1.0.0"},"packages/z-one/node_modules/shared":{"version":"2.0.0"}}}"#,
        );
        // `a-two` installed last: only its hoisted copy remains in the receipt.
        write(
            &owner.join("node_modules/.package-lock.json"),
            r#"{"packages":{"":{},"node_modules/shared":{"version":"1.0.0"}}}"#,
        );
        write(
            &owner.join("node_modules/shared/package.json"),
            r#"{"name":"shared","version":"1.0.0"}"#,
        );
        let lock = owner.join("package-lock.json");

        let report = verify_npm_member_dependencies(&a_two, &owner, Some(&lock), false).unwrap();
        assert!(report.is_clean(), "a-two: {:?}", report.findings);

        let report = verify_npm_member_dependencies(&z_one, &owner, Some(&lock), false).unwrap();
        assert_eq!(
            report.findings,
            vec![Finding {
                path: "packages/z-one/node_modules/shared".into(),
                kind: FindingKind::Missing
            }],
            "z-one must fail on its own nested copy, not pass on the sibling's"
        );
    }

    /// A workspace dependency is installed as a link, and a link has no
    /// `version` for the lock and the receipt to agree on. Its target is the
    /// artifact: the receipt must record the lock's target, and the link on disk
    /// must resolve to it. A link repointed at another member satisfies both of
    /// the older checks -- the path is a directory and the recorded target
    /// exists -- so only comparing destinations tells it apart.
    ///
    /// The link is a real one (a symlink, or a junction on Windows) rather than
    /// a stand-in, because the predicate under test is what the link resolves to.
    #[test]
    fn a_workspace_link_must_resolve_to_its_locked_target() {
        use crate::store::dirlink;

        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("ws");
        let consumer = owner.join("packages/consumer");
        write(
            &consumer.join("package.json"),
            r#"{"name":"consumer","dependencies":{"shared":"1.0.0"}}"#,
        );
        for member in ["right", "wrong"] {
            write(
                &owner.join(format!("packages/{member}/package.json")),
                &format!(r#"{{"name":"{member}","version":"1.0.0"}}"#),
            );
        }
        let link_entry = r#"{"resolved":"packages/right","link":true}"#;
        write(
            &owner.join("package-lock.json"),
            &format!(
                r#"{{"lockfileVersion":3,"packages":{{"":{{}},"node_modules/shared":{link_entry},"packages/right":{{}},"packages/wrong":{{}}}}}}"#
            ),
        );
        let receipt = owner.join("node_modules/.package-lock.json");
        write(
            &receipt,
            &format!(r#"{{"packages":{{"":{{}},"node_modules/shared":{link_entry}}}}}"#),
        );
        let link = owner.join("node_modules/shared");
        let right = owner.join("packages/right");
        let wrong = owner.join("packages/wrong");
        dirlink::create(&right, &link).unwrap();
        let lock = owner.join("package-lock.json");

        let report = verify_npm_member_dependencies(&consumer, &owner, Some(&lock), false).unwrap();
        assert!(report.is_clean(), "{:?}", report.findings);
        assert_eq!(report.checked, 1);

        // The link now points at another member that exists. The lock and the
        // receipt are untouched, so only reading the link can notice.
        dirlink::retarget(&wrong, &link).unwrap();
        let mismatch = Finding {
            path: "node_modules/shared".into(),
            kind: FindingKind::LinkTargetMismatch {
                recorded: "packages/right".into(),
                actual: "packages/wrong".into(),
            },
        };
        let report = verify_npm_member_dependencies(&consumer, &owner, Some(&lock), false).unwrap();
        assert_eq!(report.findings, vec![mismatch.clone()]);
        let described = report.findings[0].describe();
        assert!(
            described.contains("packages/right") && described.contains("packages/wrong"),
            "{described}"
        );
        // The whole-tree check reads the receipt, which records the same target.
        let report = verify_node(&owner).unwrap();
        assert_eq!(report.findings, vec![mismatch.clone()]);

        // The link is correct again, but the receipt -- what the last install
        // put down -- names another member.
        dirlink::retarget(&right, &link).unwrap();
        write(
            &receipt,
            r#"{"packages":{"":{},"node_modules/shared":{"resolved":"packages/wrong","link":true}}}"#,
        );
        let report = verify_npm_member_dependencies(&consumer, &owner, Some(&lock), false).unwrap();
        assert_eq!(report.findings, vec![mismatch.clone()]);

        // A link replaced by a real directory is not the locked artifact either.
        write(
            &receipt,
            &format!(r#"{{"packages":{{"":{{}},"node_modules/shared":{link_entry}}}}}"#),
        );
        dirlink::remove(&link).unwrap();
        write(&link.join("package.json"), r#"{"name":"shared"}"#);
        let report = verify_npm_member_dependencies(&consumer, &owner, Some(&lock), false).unwrap();
        assert!(
            matches!(
                report.findings.as_slice(),
                [Finding {
                    kind: FindingKind::LinkTargetMismatch { recorded, actual },
                    ..
                }] if recorded == "packages/right" && actual == "node_modules/shared"
            ),
            "{:?}",
            report.findings
        );
    }

    /// Without a current lock there is no install location to check, so the
    /// member check reports a missing receipt instead of a vacuous pass.
    #[test]
    fn a_member_without_a_current_lock_is_not_reported_clean() {
        let temp = tempfile::tempdir().unwrap();
        let owner = temp.path().join("ws");
        let one = owner.join("packages/one");
        write(
            &one.join("package.json"),
            r#"{"dependencies":{"is-odd":"3.0.1"}}"#,
        );

        let report = verify_npm_member_dependencies(&one, &owner, None, false).unwrap();
        assert!(!report.is_clean(), "{:?}", report.findings);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, FindingKind::ReceiptMissing);
    }

    /// L1: the native lockfile's digest is compared against what was recorded.
    #[test]
    fn a_replaced_native_lock_is_found() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("uv.lock"), "version = 1\n").unwrap();
        let digest = super::super::file_sha256(&root.join("uv.lock")).unwrap();

        assert!(verify_native_lock(root, "uv.lock", &digest)
            .unwrap()
            .is_none());
        // Case must not matter: a digest read back from a file may be either.
        assert!(verify_native_lock(root, "uv.lock", &digest.to_uppercase())
            .unwrap()
            .is_none());

        std::fs::write(root.join("uv.lock"), "version = 2\n").unwrap();
        let finding = verify_native_lock(root, "uv.lock", &digest)
            .unwrap()
            .unwrap();
        assert!(matches!(finding.kind, FindingKind::DigestMismatch { .. }));
        // The wording has to say what happened. "is version <sha256>" was the
        // first attempt and reads as nonsense to whoever has to act on it.
        assert!(
            finding
                .describe()
                .contains("has changed since it was installed"),
            "{}",
            finding.describe()
        );

        std::fs::remove_file(root.join("uv.lock")).unwrap();
        assert!(matches!(
            verify_native_lock(root, "uv.lock", &digest)
                .unwrap()
                .unwrap()
                .kind,
            FindingKind::Missing
        ));
    }

    /// A lock recorded outside the project root is verified where it lives.
    ///
    /// An npm workspace member records the root `package-lock.json`, which is
    /// absolute in `osdk.lock`. Treating it as relative reported a present lock
    /// as missing and made `--verify` fail on a correct install.
    #[test]
    fn an_absolute_recorded_native_lock_is_verified_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project/workspaces/config");
        std::fs::create_dir_all(&root).unwrap();
        let lock = temp.path().join("project/package-lock.json");
        std::fs::write(&lock, "{\"lockfileVersion\":3}\n").unwrap();
        let digest = super::super::file_sha256(&lock).unwrap();
        let recorded = lock.to_string_lossy().replace('\\', "/");

        assert!(verify_native_lock(&root, &recorded, &digest)
            .unwrap()
            .is_none());
        assert!(verify_native_lock(&root, &recorded, &digest.to_uppercase())
            .unwrap()
            .is_none());

        std::fs::write(&lock, "{\"lockfileVersion\":2}\n").unwrap();
        let finding = verify_native_lock(&root, &recorded, &digest)
            .unwrap()
            .unwrap();
        assert!(matches!(finding.kind, FindingKind::DigestMismatch { .. }));

        std::fs::remove_file(&lock).unwrap();
        assert!(matches!(
            verify_native_lock(&root, &recorded, &digest)
                .unwrap()
                .unwrap()
                .kind,
            FindingKind::Missing
        ));
    }

    /// The recorded shape alone decides absoluteness, without the host path API.
    #[test]
    fn recorded_paths_are_classified_without_the_host() {
        assert!(is_absolute_recorded_path("/tmp/project/package-lock.json"));
        assert!(is_absolute_recorded_path("C:/project/package-lock.json"));
        assert!(is_absolute_recorded_path(
            "\\\\server\\share\\package-lock.json"
        ));
        assert!(!is_absolute_recorded_path("package-lock.json"));
        assert!(!is_absolute_recorded_path("../package-lock.json"));
    }

    /// Receipt paths are `/`-separated wherever they were written, and both
    /// spellings resolve on every platform.
    ///
    /// Not `#[cfg(windows)]`-gated: a receipt written on one platform can be read
    /// on the other, and gating would declare that half untested -- which is
    /// where this class of bug lives.
    #[test]
    fn receipt_paths_resolve_for_either_separator() {
        assert_eq!(to_native("idna/core.py"), Path::new("idna").join("core.py"));
        assert_eq!(
            to_native("idna\\core.py"),
            Path::new("idna").join("core.py")
        );
        assert_eq!(
            to_native("./idna//core.py"),
            Path::new("idna").join("core.py")
        );
        assert_eq!(normalize("node_modules\\is-odd"), "node_modules/is-odd");
    }

    /// `site-packages` is located under either layout, on every platform.
    #[test]
    fn site_packages_is_found_under_either_layout() {
        let temp = tempfile::tempdir().unwrap();
        let unix = temp.path().join("unix");
        std::fs::create_dir_all(unix.join("lib/python3.12/site-packages")).unwrap();
        assert_eq!(
            find_site_packages(&unix).unwrap(),
            Some(unix.join("lib/python3.12/site-packages"))
        );

        let windows = temp.path().join("win");
        std::fs::create_dir_all(windows.join("Lib/site-packages")).unwrap();
        assert_eq!(
            find_site_packages(&windows).unwrap(),
            Some(windows.join("Lib").join("site-packages"))
        );

        let empty = temp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(find_site_packages(&empty).unwrap(), None);
    }

    /// A pnpm tree with fixed index paths so the fixture can catch addressing regressions.
    struct PnpmFixture {
        root: PathBuf,
        target: PathBuf,
        target_index: PathBuf,
    }

    fn integrity_of(bytes: &[u8]) -> String {
        super::sha512_integrity(bytes)
    }

    fn build_pnpm_fixture(root: &Path, layout: PnpmStoreLayout) -> PnpmFixture {
        // Two packages, not one: a single package cannot expose a mix-up between
        // "this package's files" and "some package's files", and AGENTS.md is
        // explicit that N=1 does not surface that class of bug.
        let store = root.join("store # fixture").join(layout.version());
        let virtual_store = root.join("node_modules").join(".pnpm");

        let mut lock = String::from("lockfileVersion: '9.0'\n\npackages:\n\n");
        let mut target = PathBuf::new();
        let mut target_index = PathBuf::new();

        for (name, version, index_v3, index_v10, files) in [
            (
                "ms",
                "2.1.3",
                "files/48/d3cc09fc0c25c88b9683b0935751eee88d6c41aafb6355dc3c6b83beb457f28d2be52ae30e54daf7262f7d5cb3058d535161b774203d8e230eadf2b2ba7b15-index.json",
                "index/48/d3cc09fc0c25c88b9683b0935751eee88d6c41aafb6355dc3c6b83beb457f2-ms@2.1.3.json",
                vec![
                    ("index.js", "module.exports = function ms() {}\n"),
                    ("package.json", "{\"name\":\"ms\",\"version\":\"2.1.3\"}\n"),
                ],
            ),
            (
                "@probe/is-odd",
                "3.0.1",
                "files/26/ab8ad2ee98fa6f122d3fe39366d10416c8a6441792c44d4394dbfc57af3af8a7662b629e8e0b6b219f7a2bd529ce80f799cb5a2410cb798a70e98ef036a65e-index.json",
                "index/26/ab8ad2ee98fa6f122d3fe39366d10416c8a6441792c44d4394dbfc57af3af8-@probe+is-odd@3.0.1.json",
                vec![
                    ("index.js", "module.exports = n => n % 2 === 1;\n"),
                    (
                        "package.json",
                        "{\"name\":\"@probe/is-odd\",\"version\":\"3.0.1\"}\n",
                    ),
                ],
            ),
        ] {
            let package_id = format!("{name}@{version}");
            let dir_name = package_id.replace('/', "+");
            let package_dir = virtual_store
                .join(&dir_name)
                .join("node_modules")
                .join(name);
            std::fs::create_dir_all(&package_dir).unwrap();

            let mut entries = Vec::new();
            for (file, contents) in &files {
                let path = package_dir.join(file);
                std::fs::write(&path, contents).unwrap();
                entries.push(format!(
                    "\"{file}\":{{\"integrity\":\"{}\",\"mode\":420,\"size\":{}}}",
                    integrity_of(contents.as_bytes()),
                    contents.len()
                ));
                if *file == "index.js" && name == "ms" {
                    target = path;
                }
            }

            // The tarball integrity is what addresses the store. Its value does not
            // have to be a real tarball digest for the test -- it has to be the
            // thing the lock says and the thing the store path is derived from,
            // which is the property being verified.
            let tarball = integrity_of(package_id.as_bytes());
            let index = format!(
                "{{\"name\":\"{name}\",\"version\":\"{version}\",\"files\":{{{}}}}}",
                entries.join(",")
            );
            let index_path = store.join(to_native(match layout {
                PnpmStoreLayout::V3 => index_v3,
                PnpmStoreLayout::V10 => index_v10,
            }));
            std::fs::create_dir_all(index_path.parent().unwrap()).unwrap();
            std::fs::write(&index_path, index).unwrap();
            if name == "ms" {
                target_index = index_path;
            }

            lock.push_str(&format!(
                "  '{package_id}':\n    resolution: {{integrity: {tarball}}}\n\n"
            ));
        }

        std::fs::write(root.join("pnpm-lock.yaml"), lock).unwrap();
        std::fs::write(
            root.join("node_modules").join(".modules.yaml"),
            match layout {
                PnpmStoreLayout::V3 => format!(
                    "nodeLinker: isolated\n'storeDir': '{}' # pnpm store\n",
                    store.display().to_string().replace('\'', "''")
                ),
                PnpmStoreLayout::V10 => {
                    serde_json::json!({ "nodeLinker": "isolated", "storeDir": store }).to_string()
                }
            },
        )
        .unwrap();

        PnpmFixture {
            root: root.to_path_buf(),
            target,
            target_index,
        }
    }

    /// An untampered pnpm tree verifies clean, and checks a non-zero number of files.
    ///
    /// The `checked > 0` half is the load-bearing one: a report of "0 problems"
    /// that examined nothing is the vacuous pass this module exists to prevent,
    /// and it looks identical to success in the CLI output.
    #[test]
    fn an_untouched_pnpm_tree_verifies_clean_and_actually_checks_files() {
        for layout in [PnpmStoreLayout::V3, PnpmStoreLayout::V10] {
            let temp = tempfile::tempdir().unwrap();
            build_pnpm_fixture(temp.path(), layout);
            let report = verify_node(temp.path()).unwrap();
            assert!(report.is_clean(), "{:?}", report.findings);
            assert_eq!(report.checked, 4, "both packages must be checked");
        }
    }

    /// Rewriting a file's contents is caught.
    #[test]
    fn rewriting_an_installed_file_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = build_pnpm_fixture(temp.path(), PnpmStoreLayout::V3);

        std::fs::write(&fixture.target, "module.exports = 'tampered';\n").unwrap();

        let report = verify_node(&fixture.root).unwrap();
        assert!(!report.is_clean(), "rewritten contents must be reported");
        assert!(
            report.findings.iter().any(|finding| matches!(
                finding.kind,
                FindingKind::SizeMismatch { .. } | FindingKind::DigestMismatch { .. }
            )),
            "expected a size or digest finding, got {:?}",
            report.findings
        );
    }

    /// A same-length rewrite must still be caught, which only the digest can do.
    ///
    /// Separate from the test above on purpose: if the size check were the only
    /// one, that test would still pass and the digest comparison could be deleted
    /// without any test noticing.
    #[test]
    fn a_same_size_rewrite_is_caught_by_the_digest() {
        for layout in [PnpmStoreLayout::V3, PnpmStoreLayout::V10] {
            let temp = tempfile::tempdir().unwrap();
            let fixture = build_pnpm_fixture(temp.path(), layout);
            let original = std::fs::read(&fixture.target).unwrap();
            let mut tampered = original.clone();
            tampered[0] ^= 0x20;
            std::fs::write(&fixture.target, &tampered).unwrap();

            let report = verify_node(temp.path()).unwrap();
            assert_eq!(report.checked, 4);
            assert_eq!(
                report.findings,
                [Finding {
                    path: "node_modules/.pnpm/ms@2.1.3/node_modules/ms/index.js".into(),
                    kind: FindingKind::DigestMismatch {
                        algorithm: "sha512",
                        recorded: integrity_of(&original),
                        actual: integrity_of(&tampered),
                    },
                }]
            );
            let finding = report.findings[0].describe();
            assert!(finding.contains("sha512 "), "{finding}");
        }
    }

    /// Deleting a file the receipt lists is caught.
    #[test]
    fn deleting_an_installed_file_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = build_pnpm_fixture(temp.path(), PnpmStoreLayout::V3);

        std::fs::remove_file(&fixture.target).unwrap();

        let report = verify_node(&fixture.root).unwrap();
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.kind == FindingKind::Missing),
            "a deleted file must be reported missing, got {:?}",
            report.findings
        );
    }

    #[test]
    fn an_empty_pnpm_install_tree_is_reported_rather_than_passing() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = build_pnpm_fixture(temp.path(), PnpmStoreLayout::V10);
        let virtual_store = fixture.root.join("node_modules").join(".pnpm");
        for package in std::fs::read_dir(virtual_store).unwrap() {
            std::fs::remove_dir_all(package.unwrap().path()).unwrap();
        }

        let report = verify_node(&fixture.root).unwrap();
        assert_eq!(report.checked, 0);
        assert!(matches!(
            report.findings.as_slice(),
            [Finding {
                path,
                kind: FindingKind::ReceiptMissing
            }] if path == "pnpm store index"
        ));
    }

    #[test]
    fn a_missing_store_is_reported_rather_than_passing() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = build_pnpm_fixture(temp.path(), PnpmStoreLayout::V3);
        std::fs::remove_dir_all(temp.path().join("store # fixture")).unwrap();

        let report = verify_node(temp.path()).unwrap();
        assert_eq!(report.checked, 0);
        assert_eq!(report.findings.len(), 2);
        assert!(report.findings.iter().any(|finding| {
            finding.path == fixture.target_index.display().to_string()
                && matches!(
                    finding.kind,
                    FindingKind::PnpmIndexUnreadable {
                        store_version: "v3",
                        ..
                    }
                )
        }));
    }

    /// A pnpm tree takes the pnpm path even when a stale npm receipt is present.
    ///
    /// Both can coexist -- an npm install followed by a pnpm one leaves the old
    /// `.package-lock.json` behind. Reading the stale file would verify a tree that
    /// is no longer what is installed, and would do it silently.
    #[test]
    fn a_stale_npm_receipt_does_not_win_over_a_live_pnpm_store() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = build_pnpm_fixture(temp.path(), PnpmStoreLayout::V3);
        // A receipt claiming a package that does not exist: if this file were the
        // one consulted, the report would contain a Missing finding for it.
        std::fs::write(
            fixture.root.join("node_modules").join(".package-lock.json"),
            r#"{"packages":{"node_modules/ghost":{"version":"9.9.9"}}}"#,
        )
        .unwrap();

        let report = verify_node(&fixture.root).unwrap();
        assert!(
            report.is_clean(),
            "the pnpm store is authoritative here: {:?}",
            report.findings
        );
        assert!(report.checked >= 4);
    }

    /// The store address is derived from the integrity, not searched for.
    ///
    /// Pinned separately because it is the one piece of the chain that comes from
    /// measurement rather than documentation: hex-decode the base64 digest, take
    /// the first byte as the subdirectory. Measured against pnpm 9.15.1 with
    /// ms@2.1.3.
    #[test]
    fn the_store_index_path_is_derived_from_the_tarball_integrity() {
        let store = Path::new("/store");
        let path = PnpmStoreLayout::V3.index_path(
            store,
            "ms@2.1.3",
            "sha512-6FlzubTLZG3J2a/NVCAleEhjzq5oxgHyaCU9yYXvcLsvoVaHJq/s5xXI6/XXP6tz7R9xAOtHnSO/tXtF3WRTlA==",
        )
        .expect("a well-formed sha512 integrity must map to a path");
        let shown = normalize(&path.to_string_lossy());
        assert!(
            shown.ends_with(
                "files/e8/5973b9b4cb646dc9d9afcd542025784863ceae68c601f268253dc985ef70bb2fa1568726afece715c8ebf5d73fab73ed1f7100eb479d23bfb57b45dd645394-index.json"
            ),
            "derived path does not match what pnpm 9.15.1 wrote: {shown}"
        );
    }

    /// Layout detection reads the manifest string, not a host `Path`.
    ///
    /// A Windows store written by pnpm 10 is `C:\pnpm-store\v10`. On Linux that is
    /// one path component, so `Path::file_name()` returns the whole string and the
    /// store would be rejected as unsupported. Splitting on both separators keeps
    /// the raw path usable for the diagnostic while still finding the version.
    #[test]
    fn the_store_layout_accepts_both_path_separators() {
        for (path, version) in [
            ("/pnpm-store/v3", Some("v3")),
            (r"C:\pnpm-store\v3\", Some("v3")),
            ("/pnpm-store/v10/", Some("v10")),
            (r"C:\pnpm-store\v10", Some("v10")),
            (r"C:\pnpm-store\v11", None),
        ] {
            assert_eq!(
                PnpmStoreLayout::from_store_dir(path).map(PnpmStoreLayout::version),
                version,
                "{path}"
            );
        }
    }

    /// A store path written on Windows stays diagnosable on Linux.
    ///
    /// The raw manifest path must not be re-parsed with host separator rules:
    /// layout detection still finds `v10`, and the unreadable-index finding names
    /// the v10 layout and the path exactly as the manifest wrote it, instead of
    /// claiming the store layout is unsupported.
    #[test]
    fn a_windows_store_dir_is_diagnosed_instead_of_rejected_on_any_host() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let package_dir = root
            .join("node_modules")
            .join(".pnpm")
            .join("ms@2.1.3")
            .join("node_modules")
            .join("ms");
        std::fs::create_dir_all(&package_dir).unwrap();
        std::fs::write(package_dir.join("index.js"), "module.exports = 1;\n").unwrap();
        std::fs::write(
            root.join("node_modules").join(".modules.yaml"),
            r#"{"nodeLinker":"isolated","storeDir":"Z:\\osdk-pnpm-store\\v10"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\n\npackages:\n\n  'ms@2.1.3':\n    resolution: {integrity: sha512-6FlzubTLZG3J2a/NVCAleEhjzq5oxgHyaCU9yYXvcLsvoVaHJq/s5xXI6/XXP6tz7R9xAOtHnSO/tXtF3WRTlA==}\n",
        )
        .unwrap();

        let report = verify_node(root).unwrap();
        assert_eq!(report.checked, 0);
        let [finding] = report.findings.as_slice() else {
            panic!("expected one unreadable index, got {:?}", report.findings);
        };
        assert!(
            matches!(
                finding.kind,
                FindingKind::PnpmIndexUnreadable {
                    store_version: "v10",
                    ..
                }
            ),
            "{:?}",
            finding.kind
        );
        assert!(
            finding.path.starts_with(r"Z:\osdk-pnpm-store\v10"),
            "diagnostic must keep the manifest's own path: {}",
            finding.path
        );
        assert!(finding.path.contains("index"), "{}", finding.path);
    }

    /// A malformed integrity yields no path rather than a panic or a wrong one.
    #[test]
    fn a_malformed_integrity_produces_no_store_path() {
        for layout in [PnpmStoreLayout::V3, PnpmStoreLayout::V10] {
            for malformed in ["sha1-abc", "sha512-not base64!!", "sha512-", "sha512-AA=="] {
                assert!(layout
                    .index_path(Path::new("/store"), "ms@2.1.3", malformed)
                    .is_none());
            }
        }
    }

    /// Lockfile parsing stops at the end of the packages section.
    ///
    /// The first version of this test used a real `snapshots:` section and could
    /// not fail: pnpm writes those entries as `ms@2.1.3: {}`, whose key does not
    /// end in a bare `:` and carries no `resolution:` line, so overrunning the
    /// boundary contributes nothing either way.
    ///
    /// This version makes the boundary decide the outcome -- a later top-level
    /// section that does contain a parseable entry. Removing the `break` makes it
    /// fail.
    #[test]
    fn lock_parsing_stops_at_the_end_of_the_packages_section() {
        let lock = "\
lockfileVersion: '9.0'

packages:

  ms@2.1.3:
    resolution: {integrity: sha512-AAAA}

patchedDependencies:

  ghost@1.0.0:
    resolution: {integrity: sha512-BBBB}
";
        let parsed = super::pnpm_lock_integrities(lock);
        assert_eq!(
            parsed.get("ms@2.1.3").map(String::as_str),
            Some("sha512-AAAA")
        );
        assert!(
            !parsed.contains_key("ghost@1.0.0"),
            "entries after the packages section must not be collected: {parsed:?}"
        );
    }

    /// The size check short-circuits; it is not a second line of defence.
    ///
    /// Mutating the size comparison away left every tampering test green, because
    /// the digest catches the same cases. That is not a gap -- it is what the size
    /// check is for: skipping a sha512 over a file whose length already disagrees.
    /// Asserting that it *catches* tampering would therefore be asserting something
    /// the digest guarantees anyway.
    ///
    /// What is actually specific to it is the shape of the finding: a
    /// length-changing edit reports the sizes, which tells the reader how far off
    /// the file is, instead of two opaque digests.
    #[test]
    fn a_length_changing_edit_reports_sizes_rather_than_digests() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = build_pnpm_fixture(temp.path(), PnpmStoreLayout::V3);

        std::fs::write(&fixture.target, "x").unwrap();

        let report = verify_node(&fixture.root).unwrap();
        let finding = report
            .findings
            .iter()
            .find(|finding| finding.path.ends_with("ms/index.js"))
            .expect("the edited file must be reported");
        match &finding.kind {
            FindingKind::SizeMismatch { actual, .. } => assert_eq!(*actual, 1),
            other => panic!("expected a size finding for a length change, got {other:?}"),
        }
    }

    #[test]
    fn an_unreadable_index_is_reported_even_when_another_package_verifies() {
        for layout in [PnpmStoreLayout::V3, PnpmStoreLayout::V10] {
            let temp = tempfile::tempdir().unwrap();
            let fixture = build_pnpm_fixture(temp.path(), layout);
            let index: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&fixture.target_index).unwrap()).unwrap();
            let mut missing_integrity = index.clone();
            missing_integrity["files"]["index.js"]
                .as_object_mut()
                .unwrap()
                .remove("integrity")
                .unwrap();
            let mut invalid_integrity = index;
            invalid_integrity["files"]["index.js"]["integrity"] = serde_json::json!("sha512-YQ==");
            std::fs::remove_file(&fixture.target_index).unwrap();

            // Keep the other package intact for each kind of index failure.
            for broken_index in [
                None,
                Some(serde_json::json!({"name": "ms"})),
                Some(missing_integrity),
                Some(invalid_integrity),
            ] {
                if let Some(contents) = broken_index {
                    std::fs::write(&fixture.target_index, contents.to_string()).unwrap();
                }
                let report = verify_node(temp.path()).unwrap();
                assert_eq!(report.checked, 2);
                assert_eq!(report.findings.len(), 1);
                let finding = &report.findings[0];
                assert_eq!(finding.path, fixture.target_index.display().to_string());
                assert!(matches!(
                    finding.kind,
                    FindingKind::PnpmIndexUnreadable { store_version, .. }
                        if store_version == layout.version()
                ));
                let description = finding.describe();
                assert!(description.contains(layout.version()), "{description}");
                assert!(description.contains(&finding.path), "{description}");
            }
        }
    }
}
