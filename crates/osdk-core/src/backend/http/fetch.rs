//! Data files have no executable or install identity. The download cache is
//! disposable, so give the caller a verified, independent copy before trimming.
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{redirect::Policy, Url};

use super::{secure_client, store_download, validate_cached_artifact, validate_rendered_url};
use crate::backend::Ctx;
use crate::cache::downloads;
use crate::error::{Error, Result};
use crate::pipeline::{verify::verify_file, HashAlgo};

/// Fetch an immutable data file. Never infer an executable name, unpack an
/// archive, follow a link at the destination, or overwrite a different file.
pub async fn fetch_file(ctx: &Ctx, url: &str, sha256: &str, output: &Path) -> Result<()> {
    validate_rendered_url(url)?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::config("expected a SHA-256 digest (64 hex digits)"));
    }
    let digest = sha256.to_ascii_lowercase();
    if output.as_os_str().is_empty() || output.file_name().is_none() {
        return Err(Error::config("expected an output file path"));
    }
    if std::fs::symlink_metadata(output).is_ok() {
        return verify(output, &digest);
    }
    let cached = cache_path(ctx, &digest);
    let session = downloads::Session::begin(ctx).await?;
    let lock_path = ctx.dirs.cache.join("fetch-locks").join(&digest);
    downloads::safe_path(&ctx.dirs.cache, &lock_path)?;
    let lock = tokio::task::spawn_blocking(move || crate::lock::FileLock::acquire(lock_path))
        .await
        .map_err(|error| Error::other(format!("download lock failed: {error}")))??;
    downloads::record(&ctx.dirs, &cached, false)?;
    if cached.try_exists().map_err(|e| Error::io(&cached, e))? {
        if let Err(e) = verify(&cached, &digest) {
            if ctx.config.settings.offline {
                return Err(e);
            }
            std::fs::remove_file(&cached).map_err(|e| Error::io(&cached, e))?;
        }
    }
    if !cached.exists() {
        if ctx.config.settings.offline {
            return Err(Error::other("offline data file cache miss"));
        }
        let response = request(url).await?;
        store_download(response, url, &cached, &digest).await?;
    }
    export(&cached, output, &digest)?;
    drop(lock);
    session.finish(ctx, &[cached]);
    Ok(())
}

fn cache_path(ctx: &Ctx, digest: &str) -> PathBuf {
    ctx.dirs
        .downloads()
        .join("files")
        .join("sha256")
        .join(digest)
}

fn verify(path: &Path, digest: &str) -> Result<()> {
    validate_cached_artifact(path)?;
    verify_file(path, digest, HashAlgo::Sha256, "data file")
}

fn export(cached: &Path, output: &Path, digest: &str) -> Result<()> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    crate::dirs::create_dir_all(parent)?;
    let mut input = std::fs::File::open(cached).map_err(|e| Error::io(cached, e))?;
    let len = input.metadata().map_err(|e| Error::io(cached, e))?.len();
    downloads::check_free_space(parent, len)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| Error::io(parent, e))?;
    std::io::copy(&mut input, &mut tmp).map_err(|e| Error::io(output, e))?;
    tmp.as_file().sync_all().map_err(|e| Error::io(output, e))?;
    verify(tmp.path(), digest)?;
    match tmp.persist_noclobber(output) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => verify(output, digest),
        Err(e) => Err(Error::io(output, e.error)),
    }
}

// Only a canonical GitHub release asset may take one signed hop. The signed
// URL stays in memory. It is never printed, recorded, or used as a cache key.
fn release_url(from: &Url) -> bool {
    let path: Vec<_> = from.path().trim_start_matches('/').split('/').collect();
    from.scheme() == "https"
        && from.host_str() == Some("github.com")
        && from.port_or_known_default() == Some(443)
        && matches!(path.as_slice(), [_, _, "releases", "download", _, _])
        && path.iter().all(|p| !p.is_empty())
        && from.username().is_empty()
        && from.password().is_none()
        && from.fragment().is_none()
        && from.query().is_none()
}

fn release_target(to: &Url) -> bool {
    to.scheme() == "https"
        && to.host_str() == Some("release-assets.githubusercontent.com")
        && to.port_or_known_default() == Some(443)
        && to.username().is_empty()
        && to.password().is_none()
        && to.fragment().is_none()
}

async fn request(url: &str) -> Result<reqwest::Response> {
    let initial = Url::parse(url).map_err(|_| Error::config("invalid HTTPS URL"))?;
    let timeout = Duration::from_secs(7200);
    if !release_url(&initial) {
        return secure_client(url, timeout)
            .await?
            .get(initial)
            .send()
            .await
            .map_err(|e| Error::network(url, e));
    }

    // As for other GitHub releases, use the system resolver for these two
    // fixed TLS origins (including networks with a DNS proxy). No credentials.
    let client = crate::http::client_builder()
        .redirect(Policy::none())
        .read_timeout(Duration::from_secs(90))
        .timeout(timeout)
        .build()?;
    let response = client
        .get(initial)
        .send()
        .await
        .map_err(|e| Error::network(url, e))?;
    if !response.status().is_redirection() {
        return Ok(response);
    }
    let target = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| Url::parse(s).ok())
        .filter(release_target)
        .ok_or_else(|| Error::other("unexpected GitHub release asset destination"))?;
    client
        .get(target)
        .send()
        .await
        .map_err(|e| Error::network(url, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::http::tests::test_ctx;
    use crate::pipeline::verify::hash_bytes;
    use std::fs;
    use std::io::{Read, Write};

    const URL: &str = "https://downloads.example.org/release/image.img";

    #[test]
    fn only_fixed_release_origins_can_use_the_signed_hop() {
        let source = "https://github.com/org/project/releases/download/v1.2.3/image.img";
        assert!(release_url(&Url::parse(source).unwrap()));
        for s in [
            source.replace("github.com", "github.com.example.org"),
            source.replace("github.com", "github.com:8443"),
            source.replace("/releases/", "/raw/"),
            source.replace("https:", "http:"),
            source.replace("/v1.2.3/", "/"),
            format!("{source}?token=unused"),
        ] {
            assert!(!release_url(&Url::parse(&s).unwrap()), "{s}");
        }
        let signed = "https://release-assets.githubusercontent.com/path?sig=example";
        assert!(release_target(&Url::parse(signed).unwrap()));
        for s in [
            signed.replace("https:", "http:"),
            signed.replace(".com/", ".com:444/"),
            signed.replace(".com/", ".com.example.org/"),
            signed.replace("https://", "https://user@"),
            signed.replace("release-assets.githubusercontent.com", "127.0.0.1"),
            format!("{signed}#fragment"),
        ] {
            assert!(!release_target(&Url::parse(&s).unwrap()));
        }
    }

    #[tokio::test]
    async fn offline_export_survives_zero_cache_budget_and_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(root.path());
        ctx.config.settings.offline = true;
        ctx.config.settings.download_cache.max_size_bytes =
            crate::config::DownloadCacheLimit::Bytes(0);
        let digest = hash_bytes(b"data", HashAlgo::Sha256);
        let output = root.path().join("datafiles/image.zip");
        let cached = cache_path(&ctx, &digest);
        assert!(fetch_file(&ctx, URL, &digest, &output).await.is_err());
        fs::create_dir_all(cached.parent().unwrap()).unwrap();
        fs::write(&cached, b"bad").unwrap();
        assert!(fetch_file(&ctx, URL, &digest, &output).await.is_err());
        assert!(!output.exists());
        fs::write(&cached, b"data").unwrap();
        fetch_file(&ctx, URL, &digest.to_uppercase(), &output)
            .await
            .unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"data");
        assert!(!cached.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&output).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        fetch_file(&ctx, URL, &digest, &output).await.unwrap();
        fs::write(&output, b"unrelated").unwrap();
        assert!(fetch_file(&ctx, URL, &digest, &output).await.is_err());
        assert_eq!(fs::read(output).unwrap(), b"unrelated");
    }

    #[tokio::test]
    async fn invalid_requests_cannot_reuse_even_a_matching_output() {
        let root = tempfile::tempdir().unwrap();
        let ctx = test_ctx(root.path());
        let digest = hash_bytes(b"data", HashAlgo::Sha256);
        let output = root.path().join("image.img");
        fs::write(&output, b"data").unwrap();
        for url in [
            "http://example.org/file",
            "https://127.0.0.1/file",
            "https://user@example.org/file",
            "https://example.org/file?x=1",
        ] {
            assert!(fetch_file(&ctx, url, &digest, &output).await.is_err());
        }
        assert!(fetch_file(&ctx, URL, "", &output).await.is_err());
        assert!(fetch_file(&ctx, URL, &"z".repeat(64), &output)
            .await
            .is_err());
        #[cfg(unix)]
        {
            let symlink = root.path().join("link");
            std::os::unix::fs::symlink(output, &symlink).unwrap();
            assert!(fetch_file(&ctx, URL, &digest, &symlink).await.is_err());
        }
    }

    #[tokio::test]
    async fn publication_requires_a_complete_bounded_verified_body() {
        let root = tempfile::tempdir().unwrap();
        let digest = hash_bytes(b"data", HashAlgo::Sha256);
        let output = root.path().join("cache-entry");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (status, header, body, ok) in [
            (206, "Content-Length: 4", "data", false),
            (200, "Content-Length: 4294967297", "", false),
            (200, "Content-Length: 4", "oops", false),
            (
                200,
                "Transfer-Encoding: chunked",
                "4\r\ndata\r\n0\r\n\r\n",
                true,
            ),
        ] {
            // Exercise the actual streaming path with no external network or DNS.
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let local = format!("http://{}/image", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener.accept().unwrap();
                let mut buf = [0; 2048];
                assert!(conn.read(&mut buf).unwrap() > 0);
                write!(
                    conn,
                    "HTTP/1.1 {status} test\r\n{header}\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
            });
            let response = client.get(local).send().await.unwrap();
            let result = store_download(response, URL, &output, &digest).await;
            server.join().unwrap();
            assert_eq!(result.is_ok(), ok, "{result:?}");
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), usize::from(ok));
        }
        assert_eq!(fs::read(output).unwrap(), b"data");
    }
}
