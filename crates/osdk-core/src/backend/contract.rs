#![cfg(test)]

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use super::{Backend, Ctx, InstallCtx};
use crate::config::Config;
use crate::dirs::Dirs;
use crate::error::Result;
use crate::pipeline::{self, ArchiveKind, Checksum, HashAlgo, PipelineCtx};
use crate::platform::Platform;
use crate::source::Source;
use crate::store::Cas;
use crate::version::{ToolRequest, ToolVersion, VersionInfo};

struct ContractBackend {
    id: &'static str,
    fail_after_pipeline: bool,
}

#[async_trait]
impl Backend for ContractBackend {
    fn id(&self) -> &str {
        self.id
    }

    fn default_sources(&self) -> Vec<Source> {
        Vec::new()
    }

    fn probe_url(&self, _ctx: &Ctx, _source: &Source) -> Option<String> {
        None
    }

    async fn list_remote_versions(&self, _ctx: &Ctx) -> Result<Vec<VersionInfo>> {
        Ok(vec![VersionInfo::stable("1.0.0")])
    }

    async fn install_inner(&self, install: &InstallCtx<'_>, version: &ToolVersion) -> Result<()> {
        let plan = pipeline::locked_install_plan(self.id(), version, true)?
            .expect("contract uses a locked artifact");
        let context = PipelineCtx {
            client: &install.ctx.client,
            dirs: &install.ctx.dirs,
            cas: &install.ctx.cas,
            link_mode: install.ctx.config.settings.link_mode,
            show_progress: false,
            offline: true,
            require_checksums: true,
        };
        pipeline::run(&plan, &context).await?;
        if self.fail_after_pipeline {
            std::fs::remove_dir_all(install.ctx.dirs.install_path(self.id(), &version.version))
                .unwrap();
            return Err(crate::Error::other("fixture post-install rollback"));
        }
        Ok(())
    }

    fn bin_paths(&self, ctx: &Ctx, version: &ToolVersion) -> Result<Vec<PathBuf>> {
        Ok(vec![ctx
            .dirs
            .install_path(self.id(), &version.version)
            .join("bin")])
    }

    fn bin_names(&self, _ctx: &Ctx, _version: &ToolVersion) -> Result<Vec<String>> {
        Ok(vec!["contract-tool".into()])
    }
}

fn context(root: &std::path::Path) -> Ctx {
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
            settings: crate::config::Settings {
                offline: true,
                require_checksums: true,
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

fn fixture_archive(path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    let contents = b"#!/bin/sh\nprintf contract\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(contents.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, "root/bin/contract-tool", &contents[..])
        .unwrap();
    builder.finish().unwrap();
}

#[cfg(unix)]
fn real_backend_fixture(id: &str, path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    let files: Vec<(&str, &[u8])> = match id {
        "node" => vec![("root/bin/node", b"#!/bin/sh\nprintf node\n")],
        "npm" => vec![("root/bin/npm-cli.js", b""), ("root/bin/npx-cli.js", b"")],
        "go" => vec![("root/bin/go", b"#!/bin/sh\nprintf go\n")],
        "python" => vec![("root/bin/python", b"#!/bin/sh\nprintf python\n")],
        "java" => vec![("root/bin/java", b"#!/bin/sh\nprintf java\n")],
        "maven" => vec![("root/bin/mvn", b"#!/bin/sh\nprintf maven\n")],
        "gradle" => vec![("root/bin/gradle", b"#!/bin/sh\nprintf gradle\n")],
        "kotlin" => vec![("root/bin/kotlinc", b"#!/bin/sh\nprintf kotlin\n")],
        "pnpm" => vec![
            ("root/bin/pnpm.mjs", b"// pnpm fixture\n"),
            ("root/bin/pnpx.mjs", b"// pnpx fixture\n"),
        ],
        "yarn" => vec![("root/bin/yarn.js", b"")],
        "deno" => vec![("root/deno", b"#!/bin/sh\nprintf deno\n")],
        "bun" => vec![("root/bin/bun", b"#!/bin/sh\nprintf bun\n")],
        // Zig ships its binary at the archive root, next to `lib/`.
        "zig" => vec![("root/zig", b"#!/bin/sh\nprintf zig\n")],
        _ => vec![("root/bin/tool", b"#!/bin/sh\nprintf tool\n")],
    };
    for (entry, contents) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, entry, contents).unwrap();
    }
    builder.finish().unwrap();
}

#[tokio::test]
async fn all_builtin_backend_ids_satisfy_the_lifecycle_contract() {
    let expected = [
        "node",
        "npm",
        "go",
        "python",
        "java",
        "maven",
        "gradle",
        "kotlin",
        "rust",
        "pnpm",
        "yarn",
        "deno",
        "bun",
        "zig",
        // One backend per Android SDK package family.
        "android-platform-tools",
        "android-cmdline-tools",
        "android-build-tools",
        "android-ndk",
        "android-cmake",
        "android-platforms",
        "android-emulator",
        "android-sources",
        "android-system-images",
    ];
    assert_eq!(crate::backend::registry::Registry::new().ids(), expected);

    for id in expected.into_iter().chain(["github:example/tool"]) {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = context(temporary.path());
        let backend = ContractBackend {
            id,
            fail_after_pipeline: false,
        };
        let request = ToolRequest::parse(&format!("{id}@1.0.0")).unwrap();
        let mut resolved = backend.resolve_version(&ctx, &request).await.unwrap();
        assert_eq!(resolved.version, "1.0.0");

        let file_name = "contract.tgz";
        let archive = pipeline::artifact_cache_path(&ctx.dirs, id, "1.0.0", file_name).unwrap();
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        fixture_archive(&archive);
        let checksum = pipeline::verify::hash_file(&archive, HashAlgo::Sha256).unwrap();
        resolved.options.extend(std::collections::BTreeMap::from([
            (
                pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
                "https://invalid.example/contract.tgz".into(),
            ),
            (
                pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(),
                file_name.into(),
            ),
            (
                pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
                format!("sha256:{checksum}"),
            ),
        ]));
        backend
            .install(&InstallCtx { ctx: &ctx }, &resolved)
            .await
            .unwrap();

        let install = ctx.dirs.install_path(id, "1.0.0");
        assert!(install.join(".osdk-complete").is_file(), "{id}");
        assert!(pipeline::artifact_receipt(&ctx.dirs, id, "1.0.0").is_some());
        let binary = backend.bin_paths(&ctx, &resolved).unwrap()[0].join("contract-tool");
        assert!(binary.is_file(), "{id}");
        #[cfg(unix)]
        {
            let output = std::process::Command::new(&binary).output().unwrap();
            assert!(output.status.success(), "{id}");
            assert_eq!(output.stdout, b"contract", "{id}");
        }
        backend.uninstall(&ctx, &resolved).await.unwrap();
        assert!(!install.exists(), "{id}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn real_builtin_backends_install_and_uninstall_locked_fixtures() {
    for id in [
        "node", "npm", "go", "python", "java", "maven", "gradle", "kotlin", "pnpm", "yarn", "deno",
        "bun", "zig",
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let ctx = context(temporary.path());
        let registry = crate::backend::registry::Registry::new();
        let backend = registry.get(id).unwrap();
        let fixture_version = match id {
            "maven" => "3.9.16",
            "gradle" => "9.7.0",
            "kotlin" => "2.4.10",
            _ => "1.0.0",
        };
        let file_name = format!("{id}.tgz");
        let archive =
            pipeline::artifact_cache_path(&ctx.dirs, id, fixture_version, &file_name).unwrap();
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        real_backend_fixture(id, &archive);
        let checksum = pipeline::verify::hash_file(&archive, HashAlgo::Sha256).unwrap();
        let mut version = ToolVersion::new(id, fixture_version);
        version.options.extend(std::collections::BTreeMap::from([
            (
                pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
                format!("https://invalid.example/{file_name}"),
            ),
            (pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(), file_name),
            (
                pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
                format!("sha256:{checksum}"),
            ),
        ]));
        backend
            .install(&InstallCtx { ctx: &ctx }, &version)
            .await
            .unwrap_or_else(|error| panic!("{id}: {error}"));
        let install = ctx.dirs.install_path(id, fixture_version);
        assert!(install.join(".osdk-complete").is_file(), "{id}");
        assert!(
            pipeline::artifact_receipt(&ctx.dirs, id, fixture_version).is_some(),
            "{id}"
        );
        assert!(
            !backend.bin_paths(&ctx, &version).unwrap().is_empty(),
            "{id}"
        );
        backend.uninstall(&ctx, &version).await.unwrap();
        assert!(!install.exists(), "{id}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn real_rust_backend_uses_isolated_fake_rustup() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let mut ctx = context(temporary.path());
    ctx.config.settings.offline = false;
    let rustup = ctx.dirs.cargo_home().join("bin/rustup");
    std::fs::create_dir_all(rustup.parent().unwrap()).unwrap();
    std::fs::write(
        &rustup,
        format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'toolchain uninstall' ]; then rm -rf '{0}/toolchains/'\"$3\"; exit 0; fi\nmkdir -p '{0}/toolchains/stable/bin'\nprintf '#!/bin/sh\\nexit 0\\n' > '{0}/toolchains/stable/bin/rustc'\nchmod +x '{0}/toolchains/stable/bin/rustc'\n",
            ctx.dirs.rustup_home().display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
    let backend = crate::backend::registry::Registry::new()
        .get("rust")
        .unwrap();
    let version = ToolVersion::new("rust", "stable");
    backend
        .install(&InstallCtx { ctx: &ctx }, &version)
        .await
        .unwrap();
    assert!(ctx
        .dirs
        .install_path("rust", "stable")
        .join(".osdk-complete")
        .is_file());
    backend.uninstall(&ctx, &version).await.unwrap();
    assert!(!ctx.dirs.install_path("rust", "stable").exists());
}

fn locked_shared_archive(
    ctx: &Ctx,
    tool: &str,
    paths: impl IntoIterator<Item = String>,
    original: &[u8],
) -> (PathBuf, ToolVersion) {
    let archive = pipeline::artifact_cache_path(&ctx.dirs, tool, "1.0.0", "tool.tgz").unwrap();
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for path in paths {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(original.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, path, original).unwrap();
    }
    std::fs::write(&archive, builder.into_inner().unwrap().finish().unwrap()).unwrap();
    let checksum = pipeline::verify::hash_file(&archive, HashAlgo::Sha256).unwrap();
    let mut tv = ToolVersion::new(tool, "1.0.0");
    tv.options.extend([
        (
            pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
            "https://example.test/tool.tgz".into(),
        ),
        (
            pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(),
            "tool.tgz".into(),
        ),
        (
            pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
            format!("sha256:{checksum}"),
        ),
    ]);
    (archive, tv)
}

#[cfg(unix)]
#[tokio::test]
async fn bun_executable_does_not_change_shared_permissions() {
    check_executable("bun", "bin/bun").await;
}

#[cfg(unix)]
#[tokio::test]
async fn deno_executable_does_not_change_shared_permissions() {
    check_executable("deno", "deno").await;
}

#[cfg(unix)]
async fn check_executable(tool: &str, command: &str) {
    use crate::store::{link::LinkMode, manifest::Manifest};
    use std::os::unix::fs::PermissionsExt;

    let bytes = b"fixture payload";
    let hash = blake3::hash(bytes).to_hex().to_string();
    for mode in [
        LinkMode::Auto,
        LinkMode::Hardlink,
        LinkMode::Symlink,
        LinkMode::Copy,
        LinkMode::Reflink,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.settings.link_mode = mode;
        let paths = [command, "doc/shared"].map(|path| format!("package/{path}"));
        let (_, version) = locked_shared_archive(&ctx, tool, paths, bytes);
        let backend = crate::backend::registry::Registry::new().get(tool).unwrap();
        let install = InstallCtx { ctx: &ctx };
        backend.install(&install, &version).await.unwrap();
        let root = ctx.dirs.install_path(tool, "1.0.0");
        let executable = root.join(command);
        for (path, expected) in [
            (ctx.cas.object_path(&hash), 0o644),
            (root.join("doc/shared"), 0o644),
            (executable.clone(), 0o755),
        ] {
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(
                path.metadata().unwrap().permissions().mode() & 0o777,
                expected,
                "{tool} {mode} {path:?}"
            );
        }
        let manifest = Manifest::load(&root).unwrap();
        let entry = manifest
            .files
            .iter()
            .find(|entry| entry.path == command)
            .unwrap();
        assert_eq!(entry.mode & 0o777, 0o755);
        assert_eq!(entry.hash.as_ref(), Some(&hash));
        assert!(entry.symlink.is_none());
        assert!(!executable.is_symlink());
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        backend.install(&install, &version).await.unwrap();
        assert_eq!(
            executable.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[tokio::test]
async fn standalone_npm_launchers_leave_shared_files_intact() {
    check_launchers("npm", [("npm", "npm-cli.js"), ("npx", "npx-cli.js")]).await;
}

#[tokio::test]
async fn standalone_pnpm_launchers_leave_shared_files_intact() {
    check_launchers("pnpm", [("pnpm", "pnpm.mjs"), ("pnpx", "pnpx.mjs")]).await;
}

#[tokio::test]
async fn standalone_yarn_launchers_leave_shared_files_intact() {
    check_launchers("yarn", [("yarn", "yarn.js"), ("yarnpkg", "yarn.js")]).await;
}

async fn check_launchers(tool: &str, commands: [(&str, &str); 2]) {
    use crate::store::link::LinkMode;
    use crate::store::manifest::Manifest;

    let suffix = if cfg!(windows) { ".cmd" } else { "" };
    let original = b"shared archive contents";
    for mode in [
        LinkMode::Auto,
        LinkMode::Copy,
        LinkMode::Hardlink,
        LinkMode::Reflink,
        LinkMode::Symlink,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = context(temp.path());
        ctx.config.settings.link_mode = mode;
        let mut paths = std::collections::BTreeSet::from(["package/doc/shared".to_owned()]);
        for (name, script) in commands {
            paths.insert(format!("package/bin/{name}{suffix}"));
            paths.insert(format!("package/bin/{script}"));
        }
        let (_archive, tv) = locked_shared_archive(&ctx, tool, paths, original);
        #[cfg(windows)]
        if mode == LinkMode::Symlink {
            if let Err(error) =
                std::os::windows::fs::symlink_file(&_archive, temp.path().join("probe"))
            {
                if error.raw_os_error() == Some(1314) {
                    continue;
                }
                panic!("{error}");
            }
        }
        let backend = crate::backend::registry::Registry::new().get(tool).unwrap();
        let install = InstallCtx { ctx: &ctx };
        backend.install(&install, &tv).await.unwrap();
        let root = ctx.dirs.install_path(tool, "1.0.0");
        let manifest = Manifest::load(&root).unwrap();
        let object = ctx
            .cas
            .object_path(blake3::hash(original).to_hex().as_str());
        assert_eq!(std::fs::read(&object).unwrap(), original, "{tool} {mode}");
        assert_eq!(std::fs::read(root.join("doc/shared")).unwrap(), original);
        for (name, script) in commands {
            let path = format!("bin/{name}{suffix}");
            let file = root.join(&path);
            assert!(!file.is_symlink());
            assert!(std::fs::read_to_string(&file).unwrap().contains(script));
            assert_eq!(
                std::fs::read(root.join("bin").join(script)).unwrap(),
                original
            );
            let entries: Vec<_> = manifest.files.iter().filter(|e| e.path == path).collect();
            assert_eq!(entries.len(), 1);
            assert!(entries[0].symlink.is_none());
            assert_eq!(
                entries[0].hash,
                Some(crate::store::hash_file(&file).unwrap())
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    object.metadata().unwrap().permissions().mode() & 0o777,
                    0o644
                );
                assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o755);
            }
        }
        let metadata = Manifest::manifest_path(&root);
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&metadata).unwrap()).unwrap();
        assert_eq!(
            record["artifact_receipt_hash"],
            crate::store::hash_file(&root.join(".osdk-artifact.json")).unwrap()
        );
        record["future_field"] = true.into();
        let before = serde_json::to_vec(&record).unwrap();
        std::fs::write(&metadata, &before).unwrap();
        let launcher = root.join(format!("bin/{}{suffix}", commands[0].0));
        std::fs::write(&launcher, b"local edit").unwrap();
        backend.install(&install, &tv).await.unwrap();
        assert_eq!(std::fs::read(&launcher).unwrap(), b"local edit");
        assert_eq!(std::fs::read(metadata).unwrap(), before);
    }
}

#[test]
fn contract_archive_shape_is_supported() {
    assert_eq!(
        ArchiveKind::from_name("contract.tgz").unwrap(),
        ArchiveKind::TarGz
    );
    let checksum = Checksum {
        algo: HashAlgo::Sha256,
        hex: "0".repeat(64),
    };
    assert_eq!(checksum.hex.len(), 64);
}

#[tokio::test]
async fn zero_retention_waits_for_backend_postprocessing_and_rollback() {
    let temporary = tempfile::tempdir().unwrap();
    let mut ctx = context(temporary.path());
    ctx.config.settings.download_cache.max_size_bytes = crate::config::DownloadCacheLimit::Bytes(0);
    let id = "cache-contract";
    let archive = pipeline::artifact_cache_path(&ctx.dirs, id, "1.0.0", "contract.tgz").unwrap();
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fixture_archive(&archive);
    let checksum = pipeline::verify::hash_file(&archive, HashAlgo::Sha256).unwrap();
    let mut version = ToolVersion::new(id, "1.0.0");
    version.options.extend(std::collections::BTreeMap::from([
        (
            pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
            "https://invalid.example/never".into(),
        ),
        (
            pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(),
            "contract.tgz".into(),
        ),
        (
            pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
            format!("sha256:{checksum}"),
        ),
    ]));
    let backend = ContractBackend {
        id,
        fail_after_pipeline: true,
    };
    assert!(backend
        .install(&InstallCtx { ctx: &ctx }, &version)
        .await
        .is_err());
    assert!(archive.exists());
    assert!(!ctx
        .dirs
        .install_path(id, "1.0.0")
        .join(".osdk-complete")
        .exists());
    let backend = ContractBackend {
        id,
        fail_after_pipeline: false,
    };
    backend
        .install(&InstallCtx { ctx: &ctx }, &version)
        .await
        .unwrap();
    assert!(!archive.exists());
    assert!(ctx
        .dirs
        .install_path(id, "1.0.0")
        .join("bin/contract-tool")
        .is_file());
    assert!(ctx
        .dirs
        .install_path(id, "1.0.0")
        .join(".osdk-complete")
        .is_file());
}
