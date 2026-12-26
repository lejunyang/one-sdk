//! The archive receipt is generated after CAS materialization. Its bytes have
//! no store object, so putting its hash in `files` would give GC a false live
//! reference. Keep the extension optional and the public Manifest unchanged.

use super::{
    ArtifactReceipt, VerificationEvidence, ARTIFACT_RECEIPT_FILE, ARTIFACT_RECEIPT_MAX_BYTES,
};
use crate::error::{Error, Result};
use crate::inventory::read_stable_regular_file;
use crate::store::manifest::{Drift, DriftKind, FileEntry, Manifest};
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Write};
use std::path::Path;

/// An install manifest together with its optional archive receipt baseline.
#[derive(Serialize, Deserialize)]
pub struct InstallRecord {
    #[serde(flatten)]
    pub(crate) manifest: Manifest,
    #[serde(skip_serializing_if = "Option::is_none")]
    artifact_receipt_hash: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl InstallRecord {
    pub fn load(root: &Path) -> Result<Self> {
        let path = Manifest::manifest_path(root);
        let bytes = read_stable_regular_file(&path, u64::MAX).map_err(|e| Error::io(&path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub(crate) fn replace(&self, root: &Path) -> Result<()> {
        replace(
            &Manifest::manifest_path(root),
            &serde_json::to_vec_pretty(self)?,
        )
    }
}

fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(bytes)?;
    temp.persist(path).map_err(|e| Error::io(path, e.error))?;
    Ok(())
}

fn encode(receipt: &impl Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec_pretty(receipt)?;
    if bytes.len() as u64 > ARTIFACT_RECEIPT_MAX_BYTES {
        return Err(Error::other(crate::t!("err.receipt_too_large")));
    }
    Ok(bytes)
}

pub(super) fn publish(root: &Path, manifest: Manifest, receipt: &ArtifactReceipt) -> Result<()> {
    let bytes = encode(receipt)?;
    replace(&root.join(ARTIFACT_RECEIPT_FILE), &bytes)?;
    InstallRecord {
        manifest,
        artifact_receipt_hash: Some(blake3::hash(&bytes).to_hex().to_string()),
        extra: Default::default(),
    }
    .replace(root)
}

/// Reject only metadata names at the root actually being materialized.
/// symlink_metadata also finds dangling links and uses the host filesystem's
/// case rules. A payload with the same basename in another directory is fine.
pub(super) fn check_root(root: &Path, dynamic: bool) -> Result<()> {
    for name in [
        ARTIFACT_RECEIPT_FILE,
        crate::store::manifest::MANIFEST_FILE,
        super::COMPLETE_MARKER,
    ]
    .into_iter()
    .chain(dynamic.then_some(crate::inventory::INVENTORY_FILE))
    {
        let path = root.join(name);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(path, e)),
            Ok(_) => {
                return Err(Error::other(crate::t!(
                    "err.archive_metadata_conflict",
                    name = name
                )))
            }
        }
    }
    Ok(())
}

impl InstallRecord {
    pub fn verify_install(
        &self,
        root: &Path,
        tool: &str,
        version: &str,
        aliases: &[&str],
    ) -> Result<Vec<Drift>> {
        self.verify_install_in_store(root, tool, version, aliases, None)
    }

    /// A trusted store is required to verify files materialized as CAS links.
    pub fn verify_install_in_store(
        &self,
        root: &Path,
        tool: &str,
        version: &str,
        aliases: &[&str],
        store: Option<&crate::store::Cas>,
    ) -> Result<Vec<Drift>> {
        let mut drift = self
            .manifest
            .verify_install_in_store(root, tool, version, aliases, store)?;
        let existing = drift
            .iter()
            .position(|item| item.path == ARTIFACT_RECEIPT_FILE);
        // Report the receipt once, even for manifests with both forms of
        // record. Keep it visible when doctor caps its detailed listing.
        if let Some(index) = existing {
            drift[..=index].rotate_right(1);
        } else if let Some(item) = self.receipt_drift(root)? {
            drift.insert(0, item);
        }
        Ok(drift)
    }

    fn receipt_drift(&self, root: &Path) -> Result<Option<Drift>> {
        let Some(expected) = self.artifact_receipt_hash.clone() else {
            return Ok(None);
        };
        let path = root.join(ARTIFACT_RECEIPT_FILE);
        let kind = match read_stable_regular_file(&path, ARTIFACT_RECEIPT_MAX_BYTES) {
            Ok(bytes) => {
                let actual = blake3::hash(&bytes).to_hex().to_string();
                if actual.eq_ignore_ascii_case(&expected) {
                    return Ok(None);
                }
                DriftKind::Modified { expected, actual }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => DriftKind::Missing,
            Err(e) if e.kind() == ErrorKind::FileTooLarge => DriftKind::Modified {
                expected,
                actual: String::new(),
            },
            Err(_)
                if std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) =>
            {
                DriftKind::KindChanged
            }
            Err(e) => return Err(Error::io(path, e)),
        };
        Ok(Some(Drift {
            path: ARTIFACT_RECEIPT_FILE.into(),
            kind,
        }))
    }
}

fn mismatch() -> Error {
    Error::other(crate::t!("err.receipt_mismatch"))
}

struct CheckedReceipt {
    receipt: ArtifactReceipt,
    bytes: Vec<u8>,
    // Retain the original document only when a merge must update its hash.
    manifest: Option<Vec<u8>>,
}

/// Large SDK manifests can contain hundreds of thousands of files. Decode
/// every entry with the usual schema, retaining only receipt records. Keep
/// duplicates so the caller still checks each one for conflicting hashes.
fn receipt_entries<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<FileEntry>, D::Error> {
    struct Entries;
    impl<'de> serde::de::Visitor<'de> for Entries {
        type Value = Vec<FileEntry>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            fmt.write_str("an array of manifest file entries")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while let Some(entry) = seq.next_element::<FileEntry>()? {
                if entry.path == ARTIFACT_RECEIPT_FILE {
                    entries.push(entry);
                }
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_seq(Entries)
}

/// Check and decode the same bounded read. With no record the old optional
/// receipt semantics still apply, including receipt-less native backends.
fn checked(root: &Path) -> Result<Option<CheckedReceipt>> {
    #[derive(Deserialize)]
    struct ReceiptIndex {
        artifact_receipt_hash: Option<String>,
        #[serde(deserialize_with = "receipt_entries")]
        files: Vec<FileEntry>,
    }

    let path = Manifest::manifest_path(root);
    let manifest = match read_stable_regular_file(&path, u64::MAX) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(_) => return Err(mismatch()),
    };
    let mut expected = None;
    if let Some(bytes) = &manifest {
        let index: ReceiptIndex = serde_json::from_slice(bytes).map_err(|_| mismatch())?;
        expected = index.artifact_receipt_hash;
        for entry in index.files {
            let hash = entry.hash.ok_or_else(mismatch)?;
            if entry.symlink.is_some()
                || expected
                    .as_ref()
                    .is_some_and(|value| !value.eq_ignore_ascii_case(&hash))
            {
                return Err(mismatch());
            }
            expected = Some(hash);
        }
    }

    let receipt = read_stable_regular_file(
        &root.join(ARTIFACT_RECEIPT_FILE),
        ARTIFACT_RECEIPT_MAX_BYTES,
    )
    .ok()
    .and_then(|bytes| {
        let receipt = serde_json::from_slice(&bytes).ok()?;
        Some(CheckedReceipt {
            receipt,
            bytes,
            manifest: manifest.filter(|_| expected.is_some()),
        })
    });
    if let Some(expected) = expected {
        let bytes = &receipt.as_ref().ok_or_else(mismatch)?.bytes;
        if !blake3::hash(bytes).to_hex().eq_ignore_ascii_case(&expected) {
            return Err(mismatch());
        }
    }
    Ok(receipt)
}

/// Read an installed artifact for lock publication, respecting any recorded
/// receipt digest. A missing untracked receipt still permits version-only locks.
pub fn checked_artifact_receipt_at(root: &Path) -> Result<Option<ArtifactReceipt>> {
    Ok(checked(root)?.map(|checked| checked.receipt))
}

/// A fixed archive is installed under an exclusive per-version lock. Its
/// first manifest publishes CAS references before the receipt is ready. A
/// lockfile writer must not interpret this interval as a version-only install.
pub fn checked_artifact_receipt(
    dirs: &crate::dirs::Dirs,
    tool: &str,
    version: &str,
) -> Result<Option<ArtifactReceipt>> {
    use std::fs::TryLockError;

    let path = super::install_lock_path(dirs, tool, version);
    let busy = || {
        Error::other(crate::t!(
            "err.install_in_progress",
            tool = tool,
            version = version
        ))
    };
    // Read only an existing lock. Taking a shared lock allows concurrent
    // readers, and a nonblocking attempt cannot wait on our own installer.
    let guard = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(Error::io(&path, error)),
        Ok(meta) if !meta.is_file() => {
            return Err(Error::other(crate::t!("err.invalid_install_lock")))
        }
        Ok(_) => {
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
            }
            let file = options
                .open(&path)
                .map_err(|error| Error::io(&path, error))?;
            if !file
                .metadata()
                .map_err(|error| Error::io(&path, error))?
                .is_file()
            {
                return Err(Error::other(crate::t!("err.invalid_install_lock")));
            }
            match file.try_lock_shared() {
                Ok(()) => Some(file),
                Err(TryLockError::WouldBlock) => return Err(busy()),
                Err(TryLockError::Error(error)) => return Err(Error::io(&path, error)),
            }
        }
    };
    let root = dirs.install_path(tool, version);
    let receipt = checked(&root);
    // The installer creates its permanent lock before touching the tree.
    // If the very first install started during our read, discard that read.
    if guard.is_none() && path.try_exists().map_err(|error| Error::io(&path, error))? {
        return Err(busy());
    }
    // An interrupted replacement can leave a valid, newly recorded receipt
    // before the backend finished. The version lock has been released, but
    // that candidate must not replace a pin. Legacy untracked receipts and
    // absent installs keep their existing behavior.
    let Some(checked) = receipt? else {
        return Ok(None);
    };
    if guard.is_some()
        && checked.manifest.is_some()
        && !root
            .join(super::COMPLETE_MARKER)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && !crate::store::dirlink::is_link(&meta))
    {
        return Err(Error::other(crate::t!(
            "err.install_incomplete",
            tool = tool,
            version = version
        )));
    }
    Ok(Some(checked.receipt))
}

pub(super) fn merge_artifact_evidence(
    root: &Path,
    evidence: Option<VerificationEvidence>,
) -> Result<()> {
    let Some(evidence) = evidence else {
        return Ok(());
    };
    let CheckedReceipt {
        receipt,
        bytes,
        manifest,
    } = checked(root)?.ok_or_else(mismatch)?;
    if receipt.evidence.contains(&evidence) {
        return Ok(());
    }
    // Preserve unknown fields in the receipt, evidence and manifest, and
    // never re-hash the installed tree when adding evidence.
    let mut json: serde_json::Value = serde_json::from_slice(&bytes)?;
    if json.get("evidence").is_none() {
        json["evidence"] = serde_json::json!([]);
    }
    json["evidence"]
        .as_array_mut()
        .ok_or_else(mismatch)?
        .push(serde_json::to_value(evidence)?);
    let updated = encode(&json)?;
    replace(&root.join(ARTIFACT_RECEIPT_FILE), &updated)?;
    if let Some(manifest) = manifest {
        let mut record: serde_json::Value = serde_json::from_slice(&manifest)?;
        let hash = serde_json::Value::String(blake3::hash(&updated).to_hex().to_string());
        if record.get("artifact_receipt_hash").is_some() {
            record["artifact_receipt_hash"] = hash.clone();
        }
        for entry in record["files"].as_array_mut().ok_or_else(mismatch)? {
            if entry["path"] == ARTIFACT_RECEIPT_FILE {
                entry["hash"] = hash.clone();
            }
        }
        replace(
            &Manifest::manifest_path(root),
            &serde_json::to_vec_pretty(&record)?,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> ArtifactReceipt {
        ArtifactReceipt {
            url: "https://example.invalid/archive".into(),
            file_name: "archive.tgz".into(),
            checksum: None,
            evidence: Vec::new(),
        }
    }

    #[test]
    fn recorded_receipts_are_checked_without_pinning_store_objects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(ARTIFACT_RECEIPT_FILE);
        let mut receipt = fixture();
        let size = encode(&receipt).unwrap().len();
        receipt
            .url
            .push_str(&"a".repeat(ARTIFACT_RECEIPT_MAX_BYTES as usize - size));
        publish(root, Manifest::new("fixture", "1", "copy"), &receipt).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            ARTIFACT_RECEIPT_MAX_BYTES
        );
        assert_eq!(
            checked_artifact_receipt_at(root).unwrap(),
            Some(receipt.clone())
        );
        let record = InstallRecord::load(root).unwrap();
        let drift = record.receipt_drift(root).unwrap();
        let manifest = record.manifest;
        assert!(drift.is_none());
        assert_eq!(manifest.referenced_hashes().count(), 0);
        receipt.url.push('x');
        assert!(publish(root, manifest, &receipt).is_err());
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            ARTIFACT_RECEIPT_MAX_BYTES
        );
        std::fs::write(&path, serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();
        assert!(checked_artifact_receipt_at(root).is_err());
        assert!(InstallRecord::load(root)
            .unwrap()
            .receipt_drift(root)
            .unwrap()
            .is_some());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            InstallRecord::load(root)
                .unwrap()
                .receipt_drift(root)
                .unwrap()
                .unwrap()
                .kind,
            DriftKind::Missing
        );
        assert!(checked_artifact_receipt_at(root).is_err());
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            InstallRecord::load(root)
                .unwrap()
                .receipt_drift(root)
                .unwrap()
                .unwrap()
                .kind,
            DriftKind::KindChanged
        );
        assert!(checked_artifact_receipt_at(root).is_err());
    }

    #[test]
    fn old_receipts_are_optional_until_recorded_as_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(ARTIFACT_RECEIPT_FILE);
        super::super::write_artifact_receipt_at(root, &fixture()).unwrap();
        assert_eq!(checked_artifact_receipt_at(root).unwrap(), Some(fixture()));
        Manifest::new("fixture", "1", "copy").save(root).unwrap();
        std::fs::write(&path, b"{broken").unwrap();
        assert!(checked_artifact_receipt_at(root).unwrap().is_none());
        super::super::write_artifact_receipt_at(root, &fixture()).unwrap();
        Manifest::record_tree(root, "fixture", "1").unwrap();
        assert_eq!(checked_artifact_receipt_at(root).unwrap(), Some(fixture()));
        std::fs::write(&path, serde_json::to_vec(&fixture()).unwrap()).unwrap();
        assert!(checked_artifact_receipt_at(root).is_err());
        let record = InstallRecord::load(root).unwrap();
        let drift = record.receipt_drift(root).unwrap();
        let manifest = record.manifest;
        assert!(drift.is_none());
        assert_eq!(manifest.verify(root).unwrap().len(), 1);
    }

    #[test]
    fn receipt_scan_keeps_duplicates_and_checks_unrelated_entries() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        super::super::write_artifact_receipt_at(root, &fixture()).unwrap();
        let hash = crate::store::hash_file(&root.join(ARTIFACT_RECEIPT_FILE)).unwrap();
        let check = |files: serde_json::Value| {
            let manifest = json!({ "files": files, "future": true });
            std::fs::write(Manifest::manifest_path(root), manifest.to_string()).unwrap();
            checked_artifact_receipt_at(root)
        };
        let entry = json!({ "path": ARTIFACT_RECEIPT_FILE, "hash": hash, "future": true });
        let equal = json!({ "path": ARTIFACT_RECEIPT_FILE, "hash": hash.to_uppercase() });
        let payload = json!({ "path": "bin/tool", "mode": 420 });
        assert_eq!(
            check(json!([payload, entry, payload, equal])).unwrap(),
            Some(fixture())
        );

        let conflict = json!({ "path": ARTIFACT_RECEIPT_FILE, "hash": "different" });
        for files in [
            json!([conflict, entry]),
            json!([entry, conflict]),
            json!([entry, {"path": ARTIFACT_RECEIPT_FILE}]),
            json!([entry, {"path": "bin/tool", "mode": "bad"}]),
            json!([entry, {"hash": hash}]),
            json!(null),
            json!({}),
        ] {
            assert!(check(files).is_err());
        }
    }

    #[cfg(feature = "install")]
    #[test]
    fn evidence_refresh_preserves_unknown_fields_and_unrelated_drift() {
        for native in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let path = root.join(ARTIFACT_RECEIPT_FILE);
            let manifest_path = Manifest::manifest_path(root);
            std::fs::write(root.join("payload"), b"original").unwrap();
            Manifest::record_tree(root, "fixture", "1").unwrap();
            let mut json = serde_json::to_value(fixture()).unwrap();
            json["extra"] = true.into();
            let bytes = encode(&json).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            if native {
                Manifest::record_tree(root, "fixture", "1").unwrap();
            }
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            if !native {
                manifest["artifact_receipt_hash"] =
                    blake3::hash(&bytes).to_hex().to_string().into();
            }
            manifest["future"] = true.into();
            std::fs::write(&manifest_path, encode(&manifest).unwrap()).unwrap();
            std::fs::write(root.join("payload"), b"changed").unwrap();
            let evidence = VerificationEvidence {
                kind: "fixture".into(),
                repository: "example/sample".into(),
                issuer: "example".into(),
                digest: "sample".into(),
            };
            merge_artifact_evidence(root, Some(evidence.clone())).unwrap();
            assert_eq!(
                checked_artifact_receipt_at(root).unwrap().unwrap().evidence,
                vec![evidence.clone()]
            );
            let updated = std::fs::read(&manifest_path).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&updated).unwrap()["future"],
                true
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap())
                    .unwrap()["extra"],
                true
            );
            let record = InstallRecord::load(root).unwrap();
            let drift = record.receipt_drift(root).unwrap();
            let manifest = record.manifest;
            assert!(drift.is_none());
            let drift = manifest.verify(root).unwrap();
            assert_eq!(drift.len(), 1);
            assert_eq!(drift[0].path, "payload");
            std::fs::write(&path, &bytes).unwrap();
            assert!(merge_artifact_evidence(root, Some(evidence)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(std::fs::read(&manifest_path).unwrap(), updated);
        }
    }

    #[test]
    fn reserved_names_are_checked_at_the_selected_root_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let child = root.join("child");
        std::fs::create_dir(&child).unwrap();
        for name in [
            ARTIFACT_RECEIPT_FILE,
            crate::store::manifest::MANIFEST_FILE,
            super::super::COMPLETE_MARKER,
        ] {
            std::fs::write(child.join(name), b"fixture").unwrap();
            assert!(check_root(&child, false).is_err());
            std::fs::remove_file(child.join(name)).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("absent", child.join(ARTIFACT_RECEIPT_FILE)).unwrap();
        #[cfg(windows)]
        std::fs::write(
            child.join(ARTIFACT_RECEIPT_FILE.to_ascii_uppercase()),
            b"fixture",
        )
        .unwrap();
        assert!(check_root(&child, false).is_err());
        assert!(check_root(root, false).is_ok());
    }
}
