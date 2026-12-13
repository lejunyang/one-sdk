//! Sources for npm global installs, which npm deliberately does not lock.
//!
//! A request alone is insufficient. Local archives are read before execution;
//! registry/remote archives are recovered from npm's verified cache afterwards.
//! Only a successful invocation with a matching installed manifest establishes
//! a new source; unchanged files retain their previously verified source.
//! The record is bound to the manager, prefix, manifest and bin file identities.
use super::*;
use std::io::Read;

const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const RECORD_FILE: &str = ".osdk-script-sources.json";

#[derive(Default, Serialize, Deserialize)]
struct SourceState {
    schema: u8,
    entries: BTreeMap<String, SourceEntry>,
}

#[derive(Serialize, Deserialize)]
struct SourceEntry {
    transaction: String,
    manager: String,
    binding: String,
    resolved: Option<String>,
}

struct ArchiveIdentity {
    manifest: serde_json::Value,
    digest: String,
}

enum Request {
    File {
        path: PathBuf,
        archive: ArchiveIdentity,
    },
    Registry {
        name: String,
        version: String,
    },
    Remote {
        url: String,
    },
}

/// In-memory capture of one global mutation. No argv or environment is saved.
pub struct SourceCapture {
    context: GlobalDiagnosticContext,
    transaction: String,
    requests: BTreeMap<String, Request>,
    previous: BTreeMap<String, (String, Option<String>)>,
    source_settings: BTreeMap<String, String>,
}

impl SourceCapture {
    /// Invalidate affected old identities before npm can update a package.
    /// Other commands, dry runs and pnpm do not touch this state.
    pub fn begin(context: &GlobalDiagnosticContext) -> Option<Self> {
        if context.manager.kind != GlobalManagerKind::Npm
            || !context.invocation.global
            || context.invocation.dry_run
            || context.invocation.kind == GlobalInvocationKind::Other
        {
            return None;
        }
        let config = config_layers(context);
        if !config.unreadable.is_empty() {
            return None;
        }
        // Never associate a forced osdk layout with an explicit external prefix.
        if let Some(prefix) = setting(&config, "prefix") {
            if physical(&resolve_config_path(context, prefix)) != physical(context.layout.root()) {
                return None;
            }
        }
        let mut requests = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for spec in &context.invocation.packages {
            if let Some((key, request)) = request(context, spec) {
                if requests.insert(key.clone(), request).is_some() {
                    ambiguous.insert(key);
                }
            }
        }
        requests.retain(|key, _| !ambiguous.contains(key));
        let transaction = format!("{}-{}", std::process::id(), timestamp());
        let mut capture = Self {
            context: context.clone(),
            transaction,
            requests,
            previous: BTreeMap::new(),
            source_settings: source_settings(&config),
        };
        let scope = if !context.invocation.packages.is_empty()
            && capture.requests.len() == context.invocation.packages.len()
        {
            GlobalPackageScope::named(capture.requests.keys().cloned())
        } else {
            GlobalPackageScope::from_invocation(&context.invocation)
        };
        let mut affected: BTreeSet<String> = capture.requests.keys().cloned().collect();
        // Hash files outside the state lock. Read old sources from the same
        // snapshot we invalidate, so a concurrent writer cannot be rolled back.
        for root in package_roots(&context.layout) {
            if !scope.includes(&root.install_key) && !affected.contains(&root.install_key) {
                continue;
            }
            if let Some(binding) = binding(&root) {
                capture
                    .previous
                    .insert(root.install_key.clone(), (binding, None));
            }
            affected.insert(root.install_key);
        }
        change_state(context, |state| {
            // The lock creates the prefix on a first install. Only then does
            // canonicalization yield the same path as the post-install read.
            let manager = manager_key(context);
            for key in affected {
                if let Some((binding, source)) = capture.previous.get_mut(&key) {
                    *source = state
                        .entries
                        .get(&key)
                        .and_then(|entry| entry.source(&manager, binding));
                }
                state.entries.insert(
                    key,
                    SourceEntry {
                        transaction: capture.transaction.clone(),
                        manager: manager.clone(),
                        binding: String::new(),
                        resolved: None,
                    },
                );
            }
        })?;
        Some(capture)
    }

    /// Verify replacements and restore old sources only for unchanged files.
    /// A failed command cannot establish a new source, but need not discard a
    /// source that is still bound to the exact same installed package.
    pub fn finish(self, code: i32) {
        let roots = package_roots(&self.context.layout);
        let mut verified = self.verify_replacements(code, &roots);
        for root in roots {
            if verified.contains_key(&root.install_key) {
                continue;
            }
            let Some((previous_binding, Some(previous_source))) =
                self.previous.get(&root.install_key)
            else {
                continue;
            };
            if binding(&root).as_ref() == Some(previous_binding) {
                verified.insert(
                    root.install_key,
                    (previous_source.clone(), previous_binding.clone()),
                );
            }
        }
        let _ = change_state(&self.context, |state| {
            for (key, (resolved, binding)) in verified {
                if let Some(entry) = state.entries.get_mut(&key) {
                    // An overlapping mutation owns the newer transaction.
                    if entry.transaction == self.transaction {
                        entry.resolved = Some(resolved);
                        entry.binding = binding;
                    }
                }
            }
        });
    }

    /// Read npm's own cache and installed files; no network or package code.
    fn verify_replacements(
        &self,
        code: i32,
        roots: &[PackageRoot],
    ) -> BTreeMap<String, (String, String)> {
        if code != 0 || !self.context.invocation.installs_globally() {
            return BTreeMap::new();
        }
        let config = config_layers(&self.context);
        if !config.unreadable.is_empty() || source_settings(&config) != self.source_settings {
            return BTreeMap::new();
        }
        let cache = npm_cache(&self.context, &config);
        let mut verified = BTreeMap::new();
        for root in roots {
            let Some(request) = self.requests.get(&root.install_key) else {
                continue;
            };
            let Some(before) = binding(root) else {
                continue;
            };
            let result = match request {
                Request::File {
                    path,
                    archive: original,
                } => archive(path).and_then(|current| {
                    (current.digest == original.digest).then(|| {
                        (
                            format!("file:{}", path.to_string_lossy().replace('\\', "/")),
                            current,
                        )
                    })
                }),
                Request::Registry { name, version } => cache
                    .as_ref()
                    .and_then(|cache| registry_archive(&config, cache, name, version)),
                Request::Remote { url } => cache.as_ref().and_then(|cache| {
                    cached_archive(cache, url).map(|archive| (url.clone(), archive))
                }),
            };
            let Some((resolved, archive)) = result else {
                continue;
            };
            if self
                .previous
                .get(&root.install_key)
                .is_some_and(|(old_binding, old_source)| {
                    old_binding == &before && old_source.as_ref() != Some(&resolved)
                })
            {
                // npm may succeed without replacing an already installed tool.
                // That does not establish the source of the old installation.
                continue;
            }
            let Ok(bytes) =
                read_stable_regular_file(&root.root.join("package.json"), MAX_MANIFEST_BYTES)
            else {
                continue;
            };
            let Ok(installed) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            // This checks the entire manifest (including scripts and bin), not
            // a package's self-reported name as evidence of its source.
            if installed != archive.manifest || binding(root).as_ref() != Some(&before) {
                continue;
            }
            verified.insert(root.install_key.clone(), (resolved, before));
        }
        verified
    }
}

pub(super) fn recorded_source(
    context: &GlobalDiagnosticContext,
    root: &PackageRoot,
) -> Option<String> {
    let state = read_state(context);
    let entry = state.entries.get(&root.install_key)?;
    entry.source(&manager_key(context), &binding(root)?)
}

impl SourceEntry {
    fn source(&self, manager: &str, binding: &str) -> Option<String> {
        if self.manager != manager || self.binding != binding {
            return None;
        }
        self.resolved.clone()
    }
}

fn setting<'a>(config: &'a ConfigSet, key: &str) -> Option<&'a str> {
    config
        .layers
        .iter()
        .find_map(|layer| layer.values.get(key).map(String::as_str))
}

// Keep only source-selection fields in memory so a configuration edit during
// npm execution cannot associate the result with a different cached registry.
fn source_settings(config: &ConfigSet) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for layer in &config.layers {
        for (key, value) in &layer.values {
            if matches!(key.as_str(), "cache" | "prefix" | "registry") || key.ends_with(":registry")
            {
                values.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }
    values
}

fn request(context: &GlobalDiagnosticContext, spec: &str) -> Option<(String, Request)> {
    let (key, value) = split_package_spec(spec);
    let value =
        if spec.starts_with("file:") || spec.starts_with('.') || Path::new(spec).is_absolute() {
            spec
        } else {
            value.as_deref().unwrap_or(spec)
        };
    if value.starts_with("file:") || value.starts_with('.') || Path::new(value).is_absolute() {
        let path = crate::fs::normalize_lexically(&resolve_config_path(
            context,
            value.strip_prefix("file:").unwrap_or(value),
        ));
        let archive = archive(&path)?;
        let name = archive.manifest["name"].as_str()?;
        let install_key = if spec == value { name.to_string() } else { key };
        return Some((install_key, Request::File { path, archive }));
    }
    if value.starts_with("http://") || value.starts_with("https://") {
        // An unnamed remote tarball cannot be mapped before npm resolves it.
        if spec == value || !safe_url(value) {
            return None;
        }
        return Some((key, Request::Remote { url: value.into() }));
    }
    let (name, version) = if let Some(real) = value.strip_prefix("npm:") {
        split_package_spec(real)
    } else {
        split_package_spec(spec)
    };
    let version = version?;
    // Tags/ranges need additional resolution evidence; do not guess from name.
    if semver::Version::parse(&version).is_err() || version.contains(['/', '\\', ':']) {
        return None;
    }
    Some((key, Request::Registry { name, version }))
}

fn npm_cache(context: &GlobalDiagnosticContext, config: &ConfigSet) -> Option<PathBuf> {
    let root = setting(config, "cache")
        .map(|value| resolve_config_path(context, value))
        .or_else(|| {
            if cfg!(windows) {
                env_value(&context.child_env, "LOCALAPPDATA")
                    .map(|root| PathBuf::from(root).join("npm-cache"))
            } else {
                env_value(&context.child_env, "HOME").map(|root| PathBuf::from(root).join(".npm"))
            }
        })?;
    Some(root.join("_cacache"))
}

fn registry_archive(
    config: &ConfigSet,
    cache: &Path,
    name: &str,
    version: &str,
) -> Option<(String, ArchiveIdentity)> {
    let scoped = name
        .strip_prefix('@')
        .and_then(|s| s.split_once('/'))
        .map(|(scope, _)| format!("@{scope}:registry"));
    let registry = scoped
        .as_deref()
        .and_then(|key| setting(config, key))
        .or_else(|| setting(config, "registry"))
        .unwrap_or("https://registry.npmjs.org/");
    if !safe_url(registry) {
        return None;
    }
    // npm-registry-fetch escapes the slash in a scoped packument name.
    let url = format!(
        "{}/{}",
        registry.trim_end_matches('/'),
        name.replace('/', "%2f")
    );
    let bytes = cache_content(
        cache,
        &format!("make-fetch-happen:request-cache:{url}"),
        MAX_MANIFEST_BYTES,
    )?;
    let packument: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let entry = &packument["versions"][version];
    let url = entry["dist"]["tarball"].as_str()?;
    if !safe_url(url) || !is_registry_tarball_url(url) {
        return None;
    }
    let archive = cached_archive(cache, url)?;
    let integrity = crate::pipeline::verify::parse_sri(entry["dist"]["integrity"].as_str()?)?;
    if integrity.algo != crate::pipeline::HashAlgo::Sha512 || integrity.hex != archive.digest {
        return None;
    }
    if archive.manifest["name"].as_str() != Some(name)
        || archive.manifest["version"].as_str() != Some(version)
    {
        return None;
    }
    Some((url.into(), archive))
}

fn cached_archive(cache: &Path, url: &str) -> Option<ArchiveIdentity> {
    let bytes = cache_content(
        cache,
        &format!("make-fetch-happen:request-cache:{url}"),
        MAX_ARCHIVE_BYTES,
    )?;
    archive_bytes(&bytes)
}

// cacache v5 index buckets are SHA256(key); each JSON line has a SHA1 checksum.
// Read only the exact key, never enumerate cache entries or headers/tokens.
fn cache_content(cache: &Path, key: &str, limit: u64) -> Option<Vec<u8>> {
    let hash = hex::encode(Sha256::digest(key.as_bytes()));
    let path = cache
        .join("index-v5")
        .join(&hash[..2])
        .join(&hash[2..4])
        .join(&hash[4..]);
    let bytes = read_stable_regular_file(&path, MAX_MANIFEST_BYTES).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut last = None;
    for line in text.lines() {
        let Some((checksum, json)) = line.split_once('\t') else {
            continue;
        };
        if checksum != hex::encode(sha1::Sha1::digest(json.as_bytes())) {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(json) else {
            continue;
        };
        if entry["key"].as_str() == Some(key) {
            last = Some(entry);
        }
    }
    let entry = last?;
    let checksum = crate::pipeline::verify::parse_sri(entry["integrity"].as_str()?)?;
    if checksum.algo != crate::pipeline::HashAlgo::Sha512 || checksum.hex.len() != 128 {
        return None;
    }
    let hash = &checksum.hex;
    let path = cache
        .join("content-v2/sha512")
        .join(&hash[..2])
        .join(&hash[2..4])
        .join(&hash[4..]);
    let bytes = read_stable_regular_file(&path, limit).ok()?;
    (hex::encode(sha2::Sha512::digest(&bytes)) == *hash).then_some(bytes)
}

fn archive(path: &Path) -> Option<ArchiveIdentity> {
    archive_bytes(&read_stable_regular_file(path, MAX_ARCHIVE_BYTES).ok()?)
}

fn archive_bytes(bytes: &[u8]) -> Option<ArchiveIdentity> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    let mut manifest = None;
    let mut total = 0u64;
    for entry in tar.entries().ok()? {
        let mut entry = entry.ok()?;
        total = total.checked_add(entry.size())?;
        if total > MAX_ARCHIVE_BYTES {
            return None;
        }
        if entry.path().ok()?.as_ref() != Path::new("package/package.json") {
            continue;
        }
        if manifest.is_some()
            || !entry.header().entry_type().is_file()
            || entry.size() > MAX_MANIFEST_BYTES
        {
            return None;
        }
        let mut bytes = Vec::new();
        entry
            .by_ref()
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        manifest = Some(serde_json::from_slice(&bytes).ok()?);
    }
    Some(ArchiveIdentity {
        manifest: manifest?,
        digest: hex::encode(sha2::Sha512::digest(bytes)),
    })
}

fn safe_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    !rest.split('/').next().unwrap_or("").contains('@') && !url.contains(['?', '#'])
}

fn physical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
fn manager_key(context: &GlobalDiagnosticContext) -> String {
    format!(
        "{}|{}|{}",
        physical(context.layout.root()).display(),
        physical(&context.manager.executable).display(),
        context.manager.version.as_deref().unwrap_or("?")
    )
}
fn timestamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn binding(root: &PackageRoot) -> Option<String> {
    let path = root.root.join("package.json");
    let bytes = read_stable_regular_file(&path, MAX_MANIFEST_BYTES).ok()?;
    let manifest: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let mut hash = Sha256::new();
    hash.update(root.install_key.as_bytes());
    hash.update(bytes);
    stamp(&root.root, &mut hash)?;
    stamp(&path, &mut hash)?;
    for bin in observe_bins(root, &manifest) {
        hash.update(bin.command.as_bytes());
        hash.update(bin.observation_key.as_bytes());
        match std::fs::symlink_metadata(&bin.target) {
            Ok(_) => stamp(&bin.target, &mut hash)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => hash.update(b"missing"),
            Err(_) => return None,
        }
    }
    Some(hex::encode(hash.finalize()))
}

fn stamp(path: &Path, hash: &mut Sha256) -> Option<()> {
    let metadata = std::fs::metadata(path).ok()?;
    hash.update(metadata.len().to_le_bytes());
    hash.update(format!(
        "{:?}|{:?}",
        metadata.modified().ok()?,
        metadata.created().ok()
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for value in [
            metadata.dev(),
            metadata.ino(),
            metadata.ctime() as u64,
            metadata.ctime_nsec() as u64,
        ] {
            hash.update(value.to_le_bytes());
        }
    }
    Some(())
}

fn read_state(context: &GlobalDiagnosticContext) -> SourceState {
    read_stable_regular_file(&context.layout.root().join(RECORD_FILE), MAX_MANIFEST_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SourceState>(&bytes).ok())
        .filter(|state| state.schema == 1)
        .unwrap_or_else(|| SourceState {
            schema: 1,
            entries: BTreeMap::new(),
        })
}

fn change_state(
    context: &GlobalDiagnosticContext,
    change: impl FnOnce(&mut SourceState),
) -> Option<()> {
    let path = context.layout.root().join(RECORD_FILE);
    let _lock = crate::lock::FileLock::try_acquire(path.with_extension("lock")).ok()??;
    let mut state = read_state(context);
    change(&mut state);
    let bytes = serde_json::to_vec(&state).ok()?;
    let temporary = path.with_extension(format!("{}-{}.tmp", std::process::id(), timestamp()));
    std::fs::write(&temporary, bytes).ok()?;
    let result = crate::fs::atomic_replace(&temporary, &path);
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn context(root: &Path, spec: &str, allow: &str) -> GlobalDiagnosticContext {
        GlobalDiagnosticContext {
            manager: GlobalManagerIdentity {
                kind: GlobalManagerKind::Npm,
                version: Some("12.1.0".into()),
                executable: root.join("npm/bin/npm-cli.js"),
            },
            invocation: classify_invocation(
                GlobalManagerKind::Npm,
                &[
                    "install".into(),
                    "-g".into(),
                    spec.into(),
                    format!("--allow-scripts={allow}"),
                ],
                &BTreeMap::new(),
            ),
            cwd: root.into(),
            child_env: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                (
                    "npm_config_cache".into(),
                    root.join("cache").display().to_string(),
                ),
            ]),
            layout: GlobalPackageLayout::NpmPrefix {
                prefix: root.join("prefix"),
            },
        }
    }
    fn manifest() -> serde_json::Value {
        serde_json::json!({"name":"real","version":"1.0.0","bin":{"real":"cli.js"},"scripts":{"postinstall":"node build.js"}})
    }
    fn tarball() -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let bytes = serde_json::to_vec(&manifest()).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "package/package.json", bytes.as_slice())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }
    fn install(context: &GlobalDiagnosticContext, key: &str) -> PackageRoot {
        let root = context
            .layout
            .root()
            .join(if cfg!(windows) {
                "node_modules"
            } else {
                "lib/node_modules"
            })
            .join(key);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("package.json"),
            serde_json::to_vec(&manifest()).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("cli.js"), "PLACEHOLDER").unwrap();
        PackageRoot {
            install_key: key.into(),
            root,
        }
    }
    fn cache_put(cache: &Path, key: &str, bytes: &[u8]) {
        let digest = sha2::Sha512::digest(bytes);
        let hash = hex::encode(digest);
        let path = cache
            .join("content-v2/sha512")
            .join(&hash[..2])
            .join(&hash[2..4])
            .join(&hash[4..]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        let json = serde_json::json!({"key":key,"integrity":format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(digest))}).to_string();
        let hash = hex::encode(Sha256::digest(key));
        let path = cache
            .join("index-v5")
            .join(&hash[..2])
            .join(&hash[2..4])
            .join(&hash[4..]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!(
                "\n{}\t{json}\n",
                hex::encode(sha1::Sha1::digest(json.as_bytes()))
            ),
        )
        .unwrap();
    }
    #[test]
    fn first_capture_records_the_created_prefix_identity() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fixture.tgz");
        std::fs::write(&path, tarball()).unwrap();
        let mut context = context(temp.path(), &path.display().to_string(), "real");
        // A redundant component makes the difference visible on Unix too.
        std::fs::create_dir(temp.path().join("parent")).unwrap();
        context.layout = GlobalPackageLayout::NpmPrefix {
            prefix: temp.path().join("parent/../prefix"),
        };
        assert!(!context.layout.root().exists());
        let capture = SourceCapture::begin(&context).unwrap();
        assert_eq!(
            read_state(&context).entries["real"].manager,
            manager_key(&context)
        );
        let package = install(&context, "real");
        capture.finish(0);
        assert!(recorded_source(&context, &package).is_some());
    }

    #[test]
    fn file_source_survives_without_npm_lock_and_uses_the_source_matcher() {
        for correct in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("local fixture.tgz");
            std::fs::write(&path, tarball()).unwrap();
            let source = format!("file:{}", path.display());
            let context = context(
                temp.path(),
                &path.display().to_string(),
                if correct { &source } else { "real" },
            );
            let capture = SourceCapture::begin(&context).unwrap();
            let root = install(&context, "real");
            capture.finish(0);
            assert_eq!(
                recorded_source(&context, &root),
                Some(source.replace('\\', "/"))
            );
            let report = inspect_global_packages(&context, &GlobalPackageScope::all());
            assert_eq!(report.packages[0].policy.is_blocked(), !correct);
            assert!(!report.packages[0].policy.is_unknown());
            if !correct {
                let text = render_diagnostic(&report.packages[0]).join("\n");
                assert!(text.contains("--allow-scripts='file:"), "{text}");
                assert!(text.contains("local fixture.tgz'"), "{text}");
            }
            assert!(!root
                .root
                .parent()
                .unwrap()
                .join(".package-lock.json")
                .exists());
        }
    }
    #[test]
    fn alias_capture_requires_cached_registry_integrity_and_real_name() {
        let temp = tempfile::tempdir().unwrap();
        let mut context = context(temp.path(), "alias@npm:real@1.0.0", "real");
        context.child_env.insert(
            "npm_config_registry".into(),
            "http://127.0.0.1:32100".into(),
        );
        let capture = SourceCapture::begin(&context).unwrap();
        let root = install(&context, "alias");
        let cache = temp.path().join("cache/_cacache");
        let tarball = tarball();
        let url = "http://127.0.0.1:32100/real/-/real-1.0.0.tgz";
        cache_put(
            &cache,
            &format!("make-fetch-happen:request-cache:{url}"),
            &tarball,
        );
        let data = serde_json::json!({"versions":{"1.0.0":{"dist":{"tarball":url,"integrity":format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(&tarball)))}}}});
        cache_put(
            &cache,
            "make-fetch-happen:request-cache:http://127.0.0.1:32100/real",
            &serde_json::to_vec(&data).unwrap(),
        );
        capture.finish(0);
        assert_eq!(recorded_source(&context, &root).as_deref(), Some(url));
        assert!(
            !inspect_global_packages(&context, &GlobalPackageScope::all()).packages[0]
                .policy
                .is_blocked()
        );
        context.invocation.config_args = vec!["--allow-scripts=alias".into()];
        assert!(
            inspect_global_packages(&context, &GlobalPackageScope::all()).packages[0]
                .policy
                .is_blocked()
        );
    }
    #[test]
    fn changed_missing_and_failed_records_never_reuse_old_permission() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file.tgz");
        std::fs::write(&path, tarball()).unwrap();
        let context = context(temp.path(), &path.display().to_string(), "real");
        let capture = SourceCapture::begin(&context).unwrap();
        let root = install(&context, "real");
        capture.finish(0);
        assert!(recorded_source(&context, &root).is_some());
        std::fs::write(root.root.join("cli.js"), "external-change").unwrap();
        assert!(recorded_source(&context, &root).is_none());
        let capture = SourceCapture::begin(&context).unwrap();
        install(&context, "real");
        capture.finish(7);
        assert!(recorded_source(&context, &root).is_none());
        std::fs::remove_file(context.layout.root().join(RECORD_FILE)).unwrap();
        assert!(recorded_source(&context, &root).is_none());
    }
    #[test]
    fn unchanged_old_package_and_overlapping_mutation_cannot_gain_a_source() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file.tgz");
        std::fs::write(&path, tarball()).unwrap();
        let context = context(temp.path(), &path.display().to_string(), "real");
        let root = install(&context, "real");
        let capture = SourceCapture::begin(&context).unwrap();
        capture.finish(0);
        assert!(recorded_source(&context, &root).is_none());
        let first = SourceCapture::begin(&context).unwrap();
        let second = SourceCapture::begin(&context).unwrap();
        install(&context, "real");
        first.finish(0);
        assert!(recorded_source(&context, &root).is_none());
        second.finish(7);
    }
    fn verified_registry_install(temp: &Path) -> (GlobalDiagnosticContext, PackageRoot, String) {
        let mut context = context(temp, "real@1.0.0", "real");
        context
            .child_env
            .insert("npm_config_allow_scripts".into(), "real".into());
        context.child_env.insert(
            "npm_config_registry".into(),
            "http://127.0.0.1:32100".into(),
        );
        let capture = SourceCapture::begin(&context).unwrap();
        let root = install(&context, "real");
        let cache = temp.join("cache/_cacache");
        let tarball = tarball();
        let url = "http://127.0.0.1:32100/real/-/real-1.0.0.tgz";
        cache_put(
            &cache,
            &format!("make-fetch-happen:request-cache:{url}"),
            &tarball,
        );
        let metadata = serde_json::json!({"versions":{"1.0.0":{"dist":{
            "tarball":url,
            "integrity":format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(&tarball)))
        }}}});
        cache_put(
            &cache,
            "make-fetch-happen:request-cache:http://127.0.0.1:32100/real",
            &serde_json::to_vec(&metadata).unwrap(),
        );
        capture.finish(0);
        assert_eq!(recorded_source(&context, &root).as_deref(), Some(url));
        assert!(matches!(
            inspect_global_packages(&context, &GlobalPackageScope::all()).packages[0].policy,
            GlobalScriptPolicy::Allowed { .. }
        ));
        (context, root, url.into())
    }

    #[test]
    fn unchanged_update_rebuild_and_failed_reinstall_preserve_verified_sources() {
        for (args, code) in [
            (vec!["update", "-g", "real"], 0),
            (vec!["update", "-g"], 0),
            (vec!["rebuild", "-g"], 0),
            (vec!["install", "-g", "real"], 7),
            (vec!["install", "-g", "real@1.0.0"], 0),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let (mut context, root, source) = verified_registry_install(temp.path());
            context.invocation = classify_invocation(
                GlobalManagerKind::Npm,
                &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                &context.child_env,
            );
            // No verified replacement is available for the exact-request case.
            std::fs::remove_dir_all(temp.path().join("cache")).unwrap();
            let capture = SourceCapture::begin(&context).unwrap();
            assert!(recorded_source(&context, &root).is_none());
            capture.finish(code);
            assert_eq!(
                recorded_source(&context, &root),
                Some(source),
                "{args:?}, rc {code}"
            );
            assert!(
                matches!(
                    inspect_global_packages(&context, &GlobalPackageScope::all()).packages[0]
                        .policy,
                    GlobalScriptPolicy::Allowed { .. }
                ),
                "{args:?}, rc {code}"
            );
        }
    }

    #[test]
    fn changed_update_rebuild_and_failed_reinstall_do_not_restore_sources() {
        for (args, code) in [
            (vec!["update", "-g", "real"], 0),
            (vec!["update", "-g"], 0),
            (vec!["rebuild", "-g"], 0),
            (vec!["install", "-g", "real"], 7),
        ] {
            for change_manifest in [true, false] {
                let temp = tempfile::tempdir().unwrap();
                let (mut context, root, _) = verified_registry_install(temp.path());
                context.invocation = classify_invocation(
                    GlobalManagerKind::Npm,
                    &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                    &context.child_env,
                );
                let capture = SourceCapture::begin(&context).unwrap();
                if change_manifest {
                    let mut changed = manifest();
                    changed["scripts"]["postinstall"] = "node different-build.js".into();
                    std::fs::write(
                        root.root.join("package.json"),
                        serde_json::to_vec(&changed).unwrap(),
                    )
                    .unwrap();
                } else {
                    std::fs::write(root.root.join("cli.js"), "CHANGED").unwrap();
                }
                capture.finish(code);
                assert!(
                    recorded_source(&context, &root).is_none(),
                    "{args:?}, rc {code}, manifest {change_manifest}"
                );
                assert!(
                    inspect_global_packages(&context, &GlobalPackageScope::all()).packages[0]
                        .policy
                        .is_unknown()
                );
            }
        }
    }

    #[test]
    fn restoring_unchanged_files_does_not_overwrite_a_newer_transaction() {
        let temp = tempfile::tempdir().unwrap();
        let (context, root, _) = verified_registry_install(temp.path());
        let first = SourceCapture::begin(&context).unwrap();
        let second = SourceCapture::begin(&context).unwrap();
        first.finish(7);
        assert!(recorded_source(&context, &root).is_none());
        second.finish(7);
        assert!(recorded_source(&context, &root).is_none());
    }

    #[test]
    fn named_remove_preserves_other_sources_and_manager_changes_invalidate() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file.tgz");
        std::fs::write(&path, tarball()).unwrap();
        let context = context(temp.path(), &path.display().to_string(), "real");
        let capture = SourceCapture::begin(&context).unwrap();
        let root = install(&context, "real");
        capture.finish(0);
        let mut remove = context.clone();
        remove.invocation = classify_invocation(
            GlobalManagerKind::Npm,
            &["uninstall".into(), "-g".into(), "other".into()],
            &BTreeMap::new(),
        );
        let removal = SourceCapture::begin(&remove).unwrap();
        assert!(!removal.previous.contains_key("real"));
        removal.finish(0);
        assert!(recorded_source(&context, &root).is_some());
        let mut different = context.clone();
        different.manager.version = Some("13.0.0".into());
        assert!(recorded_source(&different, &root).is_none());
        different = context.clone();
        different.layout = GlobalPackageLayout::NpmPrefix {
            prefix: temp.path().join("elsewhere"),
        };
        assert!(recorded_source(&different, &root).is_none());
    }
}
