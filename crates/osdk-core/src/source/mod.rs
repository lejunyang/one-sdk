//! Multi-source model: each SDK ships a default list of sources (official +
//! authoritative mirrors); users can add custom sources or pin one. The
//! selection strategy (auto/pinned/ordered) is applied by [`select`].

use serde::{Deserialize, Serialize};

pub mod env;
pub use env::SourceMode;
#[cfg(feature = "install")]
pub mod overrides;
pub mod select;

/// A URL template with `{version}`, `{os}`, `{arch}`, `{file}`, `{ext}`
/// placeholders that backends substitute at download time.
pub type UrlTemplate = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// The canonical upstream source.
    Official,
    /// A well-known mirror/proxy.
    Mirror,
    /// A user-provided source.
    Custom,
}

/// Rewrite a recorded artifact URL back onto its upstream host.
///
/// `osdk.lock` is committed and replayed on other machines, so a URL in it is a
/// promise about *what* to fetch, not a record of which host this machine
/// happened to be fastest to. Those two were the same string: the pipeline
/// records whichever candidate actually downloaded, and on a CN network that is
/// a mirror. So a lock produced here named `https://golang.google.cn/dl/...` for
/// go and `https://gh-proxy.com/https://github.com/...` for java, and anyone
/// replaying it was pushed through this machine's mirrors -- including people who
/// cannot reach them.
///
/// The mapping is not a hardcoded list: `pairs` is derived from the backends'
/// own `default_sources`, so a mirror is only ever rewritten to the upstream that
/// the same backend declares it mirrors. A URL matching no known mirror is
/// returned unchanged, which is what makes a user's custom source survive -- osdk
/// has no upstream to claim it corresponds to, and inventing one would be a lie
/// about provenance.
///
/// Longest prefix wins, because mirror bases nest: `gh-proxy.com/https://github.com/`
/// and `gh-proxy.com/https://api.github.com/` share a prefix, and matching the
/// shorter one first would leave `api.` stranded in the path.
pub fn canonical_upstream_url(url: &str, pairs: &[(String, String)]) -> String {
    let mut best: Option<&(String, String)> = None;
    for pair in pairs {
        if pair.0.is_empty() || !url.starts_with(pair.0.as_str()) {
            continue;
        }
        if best.is_none_or(|current| pair.0.len() > current.0.len()) {
            best = Some(pair);
        }
    }
    match best {
        Some((mirror, official)) => {
            format!(
                "{}{}",
                official.trim_end_matches('/'),
                // Keep exactly one separator: bases may or may not carry a
                // trailing slash, and doubling it changes the request path.
                {
                    let tail = &url[mirror.len()..];
                    if tail.starts_with('/') {
                        tail.to_string()
                    } else {
                        format!("/{tail}")
                    }
                }
            )
        }
        None => url.to_string(),
    }
}

/// Compare URL path boundaries, not a raw prefix (for example `/index-other`).
pub fn url_is_under_base(value: &str, base: &str) -> bool {
    let base = base.trim_end_matches('/');
    value == base
        || value
            .strip_prefix(base)
            .is_some_and(|tail| tail.starts_with('/'))
}

/// A single download source for a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub kind: SourceKind,
    /// Version-index / metadata endpoint (may differ from the download host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_url: Option<UrlTemplate>,
    /// Base URL for archive downloads.
    pub download_url: UrlTemplate,
    /// Extra request headers (e.g. a GitHub token for python-build-standalone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Whether provider credentials may be forwarded to this endpoint.
    #[serde(default)]
    pub forward_credentials: bool,
    /// Lower is preferred when strategy is `ordered` and no probe data exists.
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
struct SourceFingerprint<'a> {
    ordinal: usize,
    id: &'a str,
    kind: SourceKind,
    index_url: Option<&'a str>,
    download_url: &'a str,
    priority: i32,
    enabled: bool,
    forward_credentials: bool,
    headers: Vec<HeaderFingerprint>,
}

#[derive(Serialize)]
struct HeaderFingerprint {
    name: String,
    value_hash: String,
}

impl Source {
    pub fn official(id: &str, download_url: &str) -> Source {
        Source {
            id: id.to_string(),
            kind: SourceKind::Official,
            index_url: None,
            download_url: download_url.to_string(),
            headers: Vec::new(),
            forward_credentials: true,
            priority: 0,
            enabled: true,
        }
    }

    pub fn mirror(id: &str, download_url: &str, priority: i32) -> Source {
        Source {
            id: id.to_string(),
            kind: SourceKind::Mirror,
            index_url: None,
            download_url: download_url.to_string(),
            headers: Vec::new(),
            forward_credentials: false,
            priority,
            enabled: true,
        }
    }

    pub fn with_index(mut self, index_url: &str) -> Source {
        self.index_url = Some(index_url.to_string());
        self
    }
}

/// A deterministic, secret-safe identity for a concrete source candidate set.
///
/// The fingerprint includes the fields that affect which endpoints are probed
/// and how they are ordered, while hashing header values so secrets are never
/// persisted in plain text.
pub(crate) fn candidate_fingerprint(sources: &[Source]) -> String {
    let encoded = sources
        .iter()
        .enumerate()
        .map(|(ordinal, source)| {
            let mut headers: Vec<HeaderFingerprint> = source
                .headers
                .iter()
                .map(|(name, value)| HeaderFingerprint {
                    name: name.to_ascii_lowercase(),
                    value_hash: blake3::hash(value.as_bytes()).to_hex().to_string(),
                })
                .collect();
            headers.sort_by(|a, b| a.name.cmp(&b.name).then(a.value_hash.cmp(&b.value_hash)));
            SourceFingerprint {
                ordinal,
                id: &source.id,
                kind: source.kind,
                index_url: source.index_url.as_deref(),
                download_url: &source.download_url,
                priority: source.priority,
                enabled: source.enabled,
                forward_credentials: source.forward_credentials,
                headers,
            }
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&encoded).unwrap_or_default();
    blake3::hash(&bytes).to_hex().to_string()
}

/// How to pick among sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Selection {
    /// Probe candidates and pick the fastest (cached with TTL).
    #[default]
    Auto,
    /// Always use the pinned source id (falls back to ordered on failure).
    Pinned,
    /// Try in priority order, first reachable wins.
    Ordered,
}

/// Result of a speed probe against one source, cached to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub source_id: String,
    /// Measured throughput in bytes/sec (higher is better). 0 = failed.
    pub throughput: f64,
    /// Time-to-first-byte in milliseconds (lower is better, tiebreak).
    pub ttfb_ms: u64,
    /// Whether the probe succeeded.
    pub ok: bool,
    /// Unix epoch seconds when this probe was taken.
    pub measured_at: u64,
}

impl ProbeResult {
    pub fn failed(source_id: &str) -> ProbeResult {
        ProbeResult {
            source_id: source_id.to_string(),
            throughput: 0.0,
            ttfb_ms: u64::MAX,
            ok: false,
            measured_at: now_secs(),
        }
    }

    /// Score used for ranking: throughput primary, ttfb as tiebreak.
    pub fn score(&self) -> f64 {
        if !self.ok {
            return f64::MIN;
        }
        // Throughput dominates; subtract a small ttfb penalty.
        self.throughput - (self.ttfb_ms as f64)
    }
}

/// Cached probe results for a tool, with a measured timestamp for TTL checks.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProbeCache {
    pub results: Vec<ProbeResult>,
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_url_matching_requires_a_path_boundary() {
        assert!(url_is_under_base(
            "https://example.test/index/package",
            "https://example.test/index/"
        ));
        assert!(!url_is_under_base(
            "https://example.test/index-other/package",
            "https://example.test/index/"
        ));
        assert!(!url_is_under_base(
            "https://example.test.evil/index/package",
            "https://example.test/index/"
        ));
    }

    #[test]
    fn score_prefers_higher_throughput() {
        let a = ProbeResult {
            source_id: "a".into(),
            throughput: 100.0,
            ttfb_ms: 50,
            ok: true,
            measured_at: 0,
        };
        let b = ProbeResult {
            source_id: "b".into(),
            throughput: 200.0,
            ttfb_ms: 60,
            ok: true,
            measured_at: 0,
        };
        assert!(b.score() > a.score());
    }

    #[test]
    fn failed_probe_scores_lowest() {
        let f = ProbeResult::failed("x");
        let ok = ProbeResult {
            source_id: "y".into(),
            throughput: 1.0,
            ttfb_ms: 999,
            ok: true,
            measured_at: 0,
        };
        assert!(ok.score() > f.score());
    }

    #[test]
    fn source_builders() {
        let s = Source::mirror(
            "tuna",
            "https://mirrors.tuna.tsinghua.edu.cn/nodejs-release/",
            10,
        )
        .with_index("https://mirrors.tuna.tsinghua.edu.cn/nodejs-release/index.json");
        assert_eq!(s.kind, SourceKind::Mirror);
        assert!(s.index_url.is_some());
        assert!(s.enabled);
    }

    #[test]
    fn probe_results_rank_best_first() {
        let mut results = [
            ProbeResult {
                source_id: "slow".into(),
                throughput: 10.0,
                ttfb_ms: 500,
                ok: true,
                measured_at: 0,
            },
            ProbeResult::failed("dead"),
            ProbeResult {
                source_id: "fast".into(),
                throughput: 5000.0,
                ttfb_ms: 300,
                ok: true,
                measured_at: 0,
            },
        ];
        results.sort_by(|a, b| b.score().total_cmp(&a.score()));
        let order: Vec<&str> = results.iter().map(|r| r.source_id.as_str()).collect();
        assert_eq!(order, vec!["fast", "slow", "dead"]);
    }

    #[test]
    fn candidate_fingerprint_changes_when_hashed_headers_change() {
        let mut source = Source::mirror("mirror", "https://mirror.example.test", 1);
        source.headers = vec![("Authorization".into(), "Bearer secret-a".into())];
        let first = candidate_fingerprint(&[source.clone()]);

        source.headers = vec![("Authorization".into(), "Bearer secret-b".into())];
        let second = candidate_fingerprint(&[source]);

        assert_ne!(first, second);
        assert!(!first.contains("secret-a"));
        assert!(!second.contains("secret-b"));
    }
}
