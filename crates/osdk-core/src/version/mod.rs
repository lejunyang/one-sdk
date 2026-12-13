//! Version request / resolution types shared across backends.

use std::collections::BTreeMap;
use std::fmt;

use crate::error::{Error, Result};

pub mod lock_pin;
pub mod resolver;

/// What the user asked for, before resolution against remote versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionSpec {
    /// Newest stable version.
    Latest,
    /// Latest LTS, optionally a named line (e.g. `lts/iron`).
    Lts(Option<String>),
    /// A prefix match, e.g. `20` matches `20.x.y`, `20.11` matches `20.11.z`.
    Prefix(String),
    /// An exact version, e.g. `20.11.1`.
    Exact(String),
    /// A version pinned verbatim with a leading `=`, e.g. `=android-36`.
    ///
    /// Distinct from [`VersionSpec::Exact`], which is what a *fully-specified
    /// semver* parses to and which still falls back to looser tiers when no
    /// literal match exists (see [`select_exact`]). `Pinned` never falls back:
    /// the request either names a published version character-for-character or
    /// it does not resolve.
    ///
    /// This exists because some catalogues use identifiers that are not versions
    /// and are not mutually exclusive under prefix matching. Android platform
    /// packages are the case that forced it: `android-36` and `android-36.1` are
    /// two different API levels, and dotted-component prefix matching makes the
    /// former match the latter, so there was previously no way to ask for
    /// exactly `android-36`.
    Pinned(String),
    /// A semver requirement from structured project metadata.
    Range(String),
    /// Use whatever is already on PATH (no management).
    System,
}

impl VersionSpec {
    pub fn parse(s: &str) -> VersionSpec {
        let s = s.trim();
        let lower = s.to_ascii_lowercase();
        match lower.as_str() {
            "latest" | "current" | "stable" | "" => return VersionSpec::Latest,
            "system" => return VersionSpec::System,
            "lts" | "lts/*" | "lts-latest" => return VersionSpec::Lts(None),
            _ => {}
        }
        if let Some(rest) = lower.strip_prefix("lts/") {
            return VersionSpec::Lts(Some(rest.to_string()));
        }
        if let Some(rest) = lower.strip_prefix("lts-") {
            return VersionSpec::Lts(Some(rest.to_string()));
        }
        // A leading `=` pins the remainder verbatim. Checked before the semver
        // classification below so `=1.2.3` is a pin rather than an Exact that
        // would still fall back to looser tiers. Case is preserved because the
        // pinned text is compared to published version strings, some of which
        // are mixed-case identifiers (`android-CANARY`).
        if let Some(rest) = s.strip_prefix('=') {
            let rest = rest.trim();
            if !rest.is_empty() {
                return VersionSpec::Pinned(rest.to_string());
            }
        }
        // Preserve explicit range semantics through config/deps string transport.
        // Bare numbers remain component prefixes; aliases/channels stay opaque.
        if (s.starts_with(['^', '~', '>', '<', '*'])
            || s.split('.').any(|part| matches!(part, "x" | "X" | "*"))
            || s.contains("||")
            || s.contains(char::is_whitespace))
            && npm_range_requirements(s).is_ok()
        {
            return VersionSpec::Range(s.to_string());
        }
        // A fully-specified semver (x.y.z, possibly with pre/build) is exact;
        // anything shorter is treated as a prefix.
        let core = s.strip_prefix('v').unwrap_or(s);
        if semver::Version::parse(core).is_ok() {
            VersionSpec::Exact(core.to_string())
        } else {
            VersionSpec::Prefix(core.to_string())
        }
    }

    pub fn parse_range(s: &str) -> Result<VersionSpec> {
        npm_range_requirements(s)?
            .first()
            .ok_or_else(|| Error::config("empty semver range"))?;
        Ok(VersionSpec::Range(s.trim().to_string()))
    }

    /// Whether one concrete published version satisfies this selector.
    ///
    /// This deliberately reuses the ordinary selector instead of duplicating
    /// prefix/range semantics in lockfile code. LTS selectors need catalogue
    /// metadata and therefore cannot be proven compatible from a version string
    /// alone.
    pub fn matches_version(&self, version: &str) -> bool {
        if matches!(self, VersionSpec::Lts(_) | VersionSpec::System) {
            return false;
        }
        let candidate = VersionInfo::stable(version);
        select_version(self, std::slice::from_ref(&candidate)).is_some()
    }
}

fn npm_range_requirements(input: &str) -> Result<Vec<semver::VersionReq>> {
    input
        .split("||")
        .map(|alternative| {
            let normalized = normalize_npm_comparators(alternative)?;
            semver::VersionReq::parse(&normalized)
                .map_err(|error| Error::config(format!("invalid semver range `{input}`: {error}")))
        })
        .collect()
}

fn normalize_npm_comparators(input: &str) -> Result<String> {
    let input = input.trim();
    if input.is_empty() {
        return Err(Error::config("empty semver range alternative"));
    }
    let tokens: Vec<&str> = input.split_whitespace().collect();
    if tokens.len() > 1 {
        Ok(tokens.join(", "))
    } else {
        Ok(input.to_string())
    }
}

impl fmt::Display for VersionSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VersionSpec::Latest => write!(f, "latest"),
            VersionSpec::Lts(None) => write!(f, "lts"),
            VersionSpec::Lts(Some(n)) => write!(f, "lts/{n}"),
            VersionSpec::Prefix(p) => write!(f, "{p}"),
            VersionSpec::Exact(v) => write!(f, "{v}"),
            // Round-trips through `parse`, so a pin echoed into a lock file or
            // an error message re-reads as the same pin.
            VersionSpec::Pinned(v) => write!(f, "={v}"),
            VersionSpec::Range(requirement) => write!(f, "{requirement}"),
            VersionSpec::System => write!(f, "system"),
        }
    }
}

/// A parsed `tool@spec` request with optional backend-specific options
/// (e.g. java distribution, rust profile).
#[derive(Debug, Clone)]
pub struct ToolRequest {
    pub backend: String,
    pub spec: VersionSpec,
    pub options: BTreeMap<String, String>,
}

impl ToolRequest {
    /// Parse and canonicalize `tool[option=value]@selector`. Dynamic namespace
    /// subjects and inline options are validated through their central schema.
    pub fn parse(s: &str) -> Result<ToolRequest> {
        let parsed = crate::tool::ToolSpec::parse(s)?;
        Ok(ToolRequest {
            backend: parsed.id.to_string(),
            spec: VersionSpec::parse(parsed.selector().unwrap_or_default()),
            options: parsed.options.into_map(),
        })
    }
}

/// A resolved concrete version, ready to install/activate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolVersion {
    pub backend: String,
    pub version: String,
    pub options: BTreeMap<String, String>,
}

impl ToolVersion {
    pub fn new(backend: impl Into<String>, version: impl Into<String>) -> ToolVersion {
        ToolVersion {
            backend: backend.into(),
            version: version.into(),
            options: BTreeMap::new(),
        }
    }
}

impl fmt::Display for ToolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.backend, self.version)
    }
}

/// Find a literal registration before interpreting version syntax.
pub fn installed_registration_name<'a>(selector: &str, installed: &'a [String]) -> Option<&'a str> {
    installed
        .iter()
        .find(|version| version.as_str() == selector.trim())
        .map(String::as_str)
}

/// Resolve a selector against installed versions. Python and Java use their
/// own rules. Rust preserves registered names. The remaining tools try the
/// complete selector before a distribution prefix fallback.
pub fn installed_match(
    ctx: &crate::backend::Ctx,
    backend_id: &str,
    spec: &str,
    is_range: bool,
    installed: &[String],
) -> Option<String> {
    if installed.is_empty() {
        return None;
    }
    if backend_id == "python" {
        return crate::backend::python::select_installed(spec, installed);
    }
    // A JDK is selected within its distribution, not by version alone.
    if backend_id == "java" {
        return crate::backend::java::select_installed(ctx, spec, is_range, installed);
    }
    let rustup_match =
        || crate::backend::rust::RustBackend::matching_managed_registration(ctx, spec, installed);
    // The generic parser treats `stable` like `latest`. For Rust it is a
    // concrete rustup channel and must never select an unrelated custom name.
    let selected =
        if backend_id == "rust" && !is_range && spec.trim().eq_ignore_ascii_case("stable") {
            rustup_match()
        } else {
            match_installed_selector(ctx, backend_id, spec, is_range, installed).or_else(|| {
                (backend_id == "rust" && !is_range)
                    .then(rustup_match)
                    .flatten()
            })
        };
    selected.filter(|version| {
        backend_id != "rust"
            || crate::backend::rust::RustBackend::toolchain_root_exists(ctx, version)
    })
}

fn match_installed_selector(
    ctx: &crate::backend::Ctx,
    backend_id: &str,
    spec: &str,
    is_range: bool,
    installed: &[String],
) -> Option<String> {
    // Parsing can normalize a registered name (e.g. a leading `v`).
    // Preserve literal names while keeping reserved selectors and ranges.
    let parse = |spec| {
        if is_range {
            VersionSpec::parse_range(spec).ok()
        } else {
            Some(VersionSpec::parse(spec))
        }
    };
    let parsed = parse(spec)?;
    if matches!(
        parsed,
        VersionSpec::Exact(_) | VersionSpec::Prefix(_) | VersionSpec::Lts(_)
    ) {
        if let Some(found) = installed_registration_name(spec, installed) {
            return Some(found.to_owned());
        }
    }
    if backend_id == "rust" {
        match &parsed {
            // The generic Exact matcher permits fuzzy matches for version
            // schemes such as Java's. Rustup treats other semver-shaped
            // strings as custom registrations.
            VersionSpec::Exact(version) => {
                return is_rust_release_version(version)
                    .then(|| installed_registration_name(version, installed))
                    .flatten()
                    .map(str::to_owned);
            }
            VersionSpec::Prefix(prefix) if !is_numeric_version_prefix(prefix) => return None,
            _ => {}
        }
    }
    let rust_host_suffix = (backend_id == "rust"
        && matches!(parsed, VersionSpec::Prefix(_) | VersionSpec::Range(_)))
    .then(|| {
        let host = crate::backend::rust::RustBackend::rustup_host(&ctx.dirs, ctx.platform);
        format!("-{host}")
    });
    let infos: Vec<_> = installed
        .iter()
        .filter(|version| {
            rust_host_suffix.as_ref().is_none_or(|suffix| {
                is_rust_release_version(version.strip_suffix(suffix).unwrap_or(version))
            })
        })
        .map(VersionInfo::stable)
        .collect();
    select_version(&parsed, &infos)
        .or_else(|| {
            if backend_id == "rust" {
                return None;
            }
            let unprefixed = strip_distribution_prefix(spec);
            if unprefixed == spec {
                return None;
            }
            let parsed = parse(unprefixed)?;
            select_version(&parsed, &infos)
        })
        .map(|info| info.version.clone())
}

pub(crate) fn is_rust_release_version(version: &str) -> bool {
    // Keep the regex engine out of the shim. Rustup accepts one major digit,
    // up to three minor digits and an optional patch of at most two digits.
    fn digits(part: &str, max: usize) -> bool {
        (1..=max).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    }
    fn component(part: &str, max: usize) -> bool {
        digits(part, max) && (part.len() == 1 || !part.starts_with('0'))
    }

    let release = match version.split_once("-beta") {
        None => version,
        Some((base, "")) => base,
        Some((base, suffix)) if suffix.strip_prefix('.').is_some_and(|n| digits(n, 2)) => base,
        _ => return false,
    };
    let mut parts = release.split('.');
    parts.next().is_some_and(|major| digits(major, 1))
        && parts.next().is_some_and(|minor| component(minor, 3))
        && parts.next().is_none_or(|patch| component(patch, 2))
        && parts.next().is_none()
}

fn is_numeric_version_prefix(prefix: &str) -> bool {
    prefix
        .trim_end_matches('.')
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Select the best matching version string from a candidate list for a spec.
///
/// `candidates` should be sorted ascending (oldest first). `is_stable` and
/// `is_lts` help resolve `latest`/`lts`. Returns the chosen version.
pub fn select_version<'a>(
    spec: &VersionSpec,
    candidates: &'a [VersionInfo],
) -> Option<&'a VersionInfo> {
    match spec {
        VersionSpec::System => None,
        VersionSpec::Latest => candidates.iter().rev().find(|v| v.stable),
        VersionSpec::Lts(None) => candidates.iter().rev().find(|v| v.lts.is_some()),
        VersionSpec::Lts(Some(line)) => candidates.iter().rev().find(|v| {
            v.lts
                .as_deref()
                .map(|l| l.eq_ignore_ascii_case(line))
                .unwrap_or(false)
        }),
        VersionSpec::Exact(want) => select_exact(want, candidates),
        VersionSpec::Range(requirement) => {
            let requirements = npm_range_requirements(requirement).ok()?;
            candidates.iter().rev().find(|candidate| {
                candidate.stable
                    && semver::Version::parse(candidate.version.trim_start_matches('v'))
                        .map(|version| {
                            requirements
                                .iter()
                                .any(|requirement| requirement.matches(&version))
                        })
                        .unwrap_or(false)
            })
        }
        VersionSpec::Pinned(want) => candidates.iter().rev().find(|v| v.version == *want),
        VersionSpec::Prefix(pfx) => {
            let want = pfx.trim_end_matches('.');
            // An identifier that names a candidate outright wins over the
            // dotted-component prefix scan below.
            //
            // Prefix matching is component-wise, so `android-36` is a prefix of
            // `android-36.1` and the newest-first scan returned the latter --
            // even though a package literally called `android-36` exists and is
            // a *different* API level. The same shape appears wherever a
            // catalogue's identifiers are not mutually exclusive under prefix
            // matching.
            //
            // Ordinary version prefixes are unaffected: `20` is not the literal
            // version of any Node release, so no candidate matches here and
            // resolution proceeds to the scan as before.
            if let Some(found) = candidates.iter().rev().find(|v| v.version == want) {
                return Some(found);
            }
            candidates
                .iter()
                .rev()
                .find(|v| version_has_prefix(&v.version, want))
        }
    }
}

/// Strip a leading `<word>-` distribution prefix: `temurin-17` -> `17`.
///
/// Used when the complete selector has no installed match. Only a left side
/// of letters and `_` counts (Foojay ids such as
/// `graalvm_community`, which SDKMAN's `-graalce` maps to), so `1.22` or
/// `1.0-rc1` stay intact.
pub fn strip_distribution_prefix(spec: &str) -> &str {
    if let Some((left, right)) = spec.split_once('-') {
        if left.starts_with(|c: char| c.is_ascii_alphabetic())
            && left.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
            && !right.is_empty()
        {
            return right;
        }
    }
    spec
}

/// Order two version strings oldest-first, the way a person reads them.
///
/// Installed-version listings came back sorted lexically, so `20.9.0` sorted
/// after `20.20.2` and every "newest installed match" pick -- `node = "20"` in a
/// shim, `osdk where node@20`, `osdk list` -- chose 20.9.0. Selection over a
/// listing assumes ascending order, so listings sort with this.
///
/// Semver pairs use semver order. Anything else is compared in runs of digits
/// (numerically) and non-digits (lexically); when one string is a prefix of the
/// other, a tail starting with a letter or `-` is a pre-release and sorts first
/// (`3.12.0rc1`, `1.0-rc1`), any other tail (`+11` build metadata, `.1`) last.
pub fn compare_version_strings(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if let (Ok(left), Ok(right)) = (semver::Version::parse(a), semver::Version::parse(b)) {
        return left.cmp(&right).then_with(|| a.cmp(b));
    }
    fn runs(text: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut start = 0;
        let bytes = text.as_bytes();
        for index in 1..=bytes.len() {
            if index == bytes.len()
                || bytes[index].is_ascii_digit() != bytes[index - 1].is_ascii_digit()
            {
                out.push(&text[start..index]);
                start = index;
            }
        }
        out
    }
    let (left, right) = (runs(a), runs(b));
    for (x, y) in left.iter().zip(&right) {
        let order = match (x.parse::<u128>(), y.parse::<u128>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    let tail_is_prerelease = |tail: Option<&&str>| {
        tail.is_some_and(|tail| tail.starts_with(|c: char| c.is_ascii_alphabetic() || c == '-'))
    };
    match left.len().cmp(&right.len()) {
        Ordering::Equal => a.cmp(b),
        Ordering::Less if tail_is_prerelease(right.get(left.len())) => Ordering::Greater,
        Ordering::Less => Ordering::Less,
        Ordering::Greater if tail_is_prerelease(left.get(right.len())) => Ordering::Less,
        Ordering::Greater => Ordering::Greater,
    }
}

/// Sort installed versions ascending and drop duplicates, as
/// `Backend::list_installed` promises its callers.
pub fn sort_installed_versions(versions: &mut Vec<String>) {
    versions.sort_by(|a, b| compare_version_strings(a, b));
    versions.dedup();
}

/// Why [`select_version_with_prerelease`] found nothing, for an error hint.
///
/// The hints this replaces each guessed a single cause -- "no version matched
/// prerelease policy" for `deno@99`, "no matching version ships a x64 asset"
/// for `node@abc` -- and sent the reader after the wrong one. This tells the
/// two real cases apart: only pre-releases match (the policy is the cause), or
/// nothing published matches at all (then the newest release is the useful
/// fact). `candidates` is ascending, as the selector expects.
pub fn no_match_hint(
    spec: &VersionSpec,
    candidates: &[VersionInfo],
    policy: crate::config::PrereleasePolicy,
) -> String {
    use crate::config::PrereleasePolicy;
    if policy != PrereleasePolicy::Allow
        && select_version_with_prerelease(spec, candidates, PrereleasePolicy::Allow).is_some()
    {
        return "only pre-releases match; name one exactly or pass `--prerelease allow`".into();
    }
    match candidates
        .iter()
        .rev()
        .find(|candidate| candidate.stable)
        .or(candidates.last())
    {
        Some(newest) => format!(
            "no published version matches; the newest is {}",
            newest.version
        ),
        None => "the version index lists no versions".into(),
    }
}

pub fn select_version_with_prerelease<'a>(
    spec: &VersionSpec,
    candidates: &'a [VersionInfo],
    policy: crate::config::PrereleasePolicy,
) -> Option<&'a VersionInfo> {
    use crate::config::PrereleasePolicy;
    // A pin names one published version character-for-character, which is the
    // clearest form of "explicit" there is; it must be able to reach a
    // pre-release without also widening the policy for anything else. Unlike
    // `Exact`, this does not require the text to be parseable semver: the
    // catalogues that need pinning use identifiers that are not (`android-36`,
    // `android-37.2-beta3`).
    let pinned = matches!(spec, VersionSpec::Pinned(_));
    let exact_prerelease = pinned
        || matches!(
            spec,
            VersionSpec::Exact(version)
                if semver::Version::parse(version)
                    .map(|version| !version.pre.is_empty())
                    .unwrap_or(false)
        );
    match policy {
        PrereleasePolicy::Never if exact_prerelease => None,
        PrereleasePolicy::Allow => match spec {
            VersionSpec::Latest => candidates.last(),
            VersionSpec::Prefix(prefix) => {
                let want = prefix.trim_end_matches('.');
                // Same exact-identifier precedence as `select_version`; kept in
                // step so the two policies cannot disagree about which candidate
                // `android-36` names.
                if let Some(found) = candidates.iter().rev().find(|v| v.version == want) {
                    return Some(found);
                }
                candidates
                    .iter()
                    .rev()
                    .find(|version| version_has_prefix(&version.version, want))
            }
            VersionSpec::Range(requirement) => {
                let requirements = npm_range_requirements(requirement).ok()?;
                candidates.iter().rev().find(|candidate| {
                    semver::Version::parse(candidate.version.trim_start_matches('v'))
                        .map(|version| {
                            requirements
                                .iter()
                                .any(|requirement| requirement.matches(&version))
                        })
                        .unwrap_or(false)
                })
            }
            _ => select_version(spec, candidates),
        },
        PrereleasePolicy::Never | PrereleasePolicy::IfExplicit => {
            if exact_prerelease {
                select_version(spec, candidates)
            } else {
                let stable = candidates
                    .iter()
                    .filter(|candidate| candidate.stable)
                    .cloned()
                    .collect::<Vec<_>>();
                let selected = select_version(spec, &stable)?;
                candidates
                    .iter()
                    .find(|candidate| candidate.version == selected.version)
            }
        }
    }
}

/// Match an exact request against candidates, scanning newest first.
///
/// Match tiers, in order:
/// 1. literal string equality;
/// 2. semver core equality, ignoring build metadata — `21.0.12` matches
///    `21.0.12+8` (and prerelease tags must agree);
/// 3. dotted-component prefix — `21.0.12` matches a four-part `21.0.12.1+1`
///    PSU when no release with the same semver core exists.
///
/// Tiers 2-3 are required for Java, whose published versions carry build
/// numbers (`+8`) and, for Patch Set Updates, a fourth numeric component that
/// is not valid semver. Strict-semver toolchains (node, go, ...) only ever
/// reach tier 1 because their candidate versions never have a fourth part.
fn select_exact<'a>(want: &str, candidates: &'a [VersionInfo]) -> Option<&'a VersionInfo> {
    if let Some(found) = candidates.iter().rev().find(|v| v.version == want) {
        return Some(found);
    }
    if let Ok(want_version) = semver::Version::parse(want.trim_start_matches('v')) {
        if let Some(found) = candidates.iter().rev().find(|v| {
            semver::Version::parse(v.version.trim_start_matches('v'))
                .map(|candidate| {
                    candidate.major == want_version.major
                        && candidate.minor == want_version.minor
                        && candidate.patch == want_version.patch
                        && candidate.pre == want_version.pre
                })
                .unwrap_or(false)
        }) {
            return Some(found);
        }
    }
    let prefix = want.trim_end_matches('.');
    candidates
        .iter()
        .rev()
        .find(|v| version_has_prefix(&v.version, prefix))
}

fn version_has_prefix(version: &str, prefix: &str) -> bool {
    if version == prefix {
        return true;
    }
    let v_parts: Vec<&str> = version.split('.').collect();
    let p_parts: Vec<&str> = prefix.split('.').collect();
    if p_parts.len() > v_parts.len() {
        return false;
    }
    v_parts.iter().zip(p_parts.iter()).all(|(a, b)| a == b)
}

/// Metadata about a single installable version.
#[derive(Debug, Clone)]
pub struct VersionInfo {
    pub version: String,
    pub stable: bool,
    /// LTS line name if this is an LTS release (e.g. `iron`), else None.
    pub lts: Option<String>,
}

impl VersionInfo {
    pub fn stable(version: impl Into<String>) -> VersionInfo {
        VersionInfo {
            version: version.into(),
            stable: true,
            lts: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_release_channels_keep_custom_names_out_of_version_matching() {
        for release in [
            "0.0",
            "1.98",
            "1.999.99",
            "1.0-beta",
            "1.2.0-beta.01",
            "1.2-beta.0",
        ] {
            assert!(is_rust_release_version(release), "{release}");
        }
        for custom in [
            "1",
            "1.",
            "1..2",
            "01.2",
            "1.01",
            "1.2.00",
            "1.1000",
            "1.0.100",
            "1.2.3.4",
            "1.2-beta.",
            "1.2-beta.101",
            "1.2-beta-beta",
            "1.2-rc",
            "v1.2",
            "1.２",
            "1.2\n",
            "1.2-local",
        ] {
            assert!(!is_rust_release_version(custom), "{custom}");
        }
    }

    #[test]
    fn selector_matches_one_concrete_version() {
        assert!(VersionSpec::parse("9").matches_version("9.15.9"));
        assert!(VersionSpec::parse("9.15").matches_version("9.15.9"));
        assert!(VersionSpec::parse("9.15.9").matches_version("9.15.9"));
        assert!(VersionSpec::parse("21.0.12").matches_version("21.0.12.1+1"));
        assert!(!VersionSpec::parse("10").matches_version("9.15.9"));
        assert!(!VersionSpec::parse("lts").matches_version("22.23.3"));
        assert!(!VersionSpec::System.matches_version("9.15.9"));
    }

    #[test]
    fn parse_specs() {
        assert_eq!(VersionSpec::parse("latest"), VersionSpec::Latest);
        assert_eq!(VersionSpec::parse("lts"), VersionSpec::Lts(None));
        assert_eq!(
            VersionSpec::parse("lts/iron"),
            VersionSpec::Lts(Some("iron".into()))
        );
        assert_eq!(VersionSpec::parse("20"), VersionSpec::Prefix("20".into()));
        assert_eq!(
            VersionSpec::parse("20.11"),
            VersionSpec::Prefix("20.11".into())
        );
        assert_eq!(
            VersionSpec::parse("v20.11.1"),
            VersionSpec::Exact("20.11.1".into())
        );
        assert_eq!(VersionSpec::parse("system"), VersionSpec::System);
    }

    #[test]
    fn parse_tool_request() {
        let r = ToolRequest::parse("node@20").unwrap();
        assert_eq!(r.backend, "node");
        assert_eq!(r.spec, VersionSpec::Prefix("20".into()));

        let r = ToolRequest::parse("go").unwrap();
        assert_eq!(r.backend, "go");
        assert_eq!(r.spec, VersionSpec::Latest);
    }

    #[test]
    fn parse_namespaced_npm_tool_requests() {
        let r = ToolRequest::parse("npm:prettier@3").unwrap();
        assert_eq!(r.backend, "npm:prettier");
        assert_eq!(r.spec, VersionSpec::Prefix("3".into()));

        let r = ToolRequest::parse("npm:@antfu/ni@0.21.12").unwrap();
        assert_eq!(r.backend, "npm:@antfu/ni");
        assert_eq!(r.spec, VersionSpec::Exact("0.21.12".into()));

        let r = ToolRequest::parse("npm:@antfu/ni").unwrap();
        assert_eq!(r.backend, "npm:@antfu/ni");
        assert_eq!(r.spec, VersionSpec::Latest);
    }

    #[test]
    fn parse_namespaced_npm_tool_requests_canonicalizes_case() {
        let r = ToolRequest::parse("npm:Prettier@3").unwrap();
        assert_eq!(r.backend, "npm:prettier");
        assert_eq!(r.spec, VersionSpec::Prefix("3".into()));

        let r = ToolRequest::parse("npm:@Antfu/Ni").unwrap();
        assert_eq!(r.backend, "npm:@antfu/ni");
        assert_eq!(r.spec, VersionSpec::Latest);
    }

    #[test]
    fn parse_inline_dynamic_options_uses_canonical_schema() {
        let request =
            ToolRequest::parse("npm:Prettier[installer=PNPM,allow_builds='Sharp, esbuild']@3")
                .unwrap();
        assert_eq!(request.backend, "npm:prettier");
        assert_eq!(request.spec, VersionSpec::Prefix("3".into()));
        assert_eq!(request.options["installer"], "pnpm");
        assert_eq!(request.options["allow_builds"], "esbuild,sharp");
    }

    #[test]
    fn parse_github_request_canonicalizes_id_and_preserves_selector() {
        let request =
            ToolRequest::parse("github:Cli/CLI.git[os=darwin,arch=amd64]@2.96.0").unwrap();
        assert_eq!(request.backend, "github:cli/cli");
        assert_eq!(request.spec, VersionSpec::Exact("2.96.0".into()));
        assert_eq!(request.options["os"], "macos");
        assert_eq!(request.options["arch"], "x64");
    }

    #[test]
    fn parse_rejects_unknown_dynamic_namespaces_and_options_early() {
        assert!(matches!(
            ToolRequest::parse("pip:ripgrep@latest"),
            Err(Error::UnknownBackend(_))
        ));
        assert_eq!(
            ToolRequest::parse("cargo:ripgrep@latest").unwrap().backend,
            "cargo:ripgrep"
        );
        assert!(ToolRequest::parse("npm:prettier[token=secret]@3").is_err());
    }

    #[test]
    fn namespaced_npm_parser_keeps_bare_npm_as_the_cli_backend() {
        let cli = ToolRequest::parse("npm").unwrap();
        assert_eq!(cli.backend, "npm");
        assert_eq!(cli.spec, VersionSpec::Latest);

        let package = ToolRequest::parse("npm:npm").unwrap();
        assert_eq!(package.backend, "npm:npm");
        assert_eq!(package.spec, VersionSpec::Latest);
    }

    #[test]
    fn rejects_invalid_namespaced_npm_requests() {
        assert!(ToolRequest::parse("npm:").is_err());
        assert!(ToolRequest::parse("npm:@antfu").is_err());
        assert!(ToolRequest::parse("npm:@antfu/ni/extra").is_err());
        assert!(ToolRequest::parse("npm:foo#bar").is_err());
        assert!(ToolRequest::parse("npm:foo?bar").is_err());
        assert!(ToolRequest::parse("npm:foo%2fbar").is_err());
        assert!(ToolRequest::parse("npm:foo bar").is_err());
        assert!(ToolRequest::parse("npm:foo\tbar").is_err());
        assert!(ToolRequest::parse("npm:foo/bar").is_err());
        assert!(ToolRequest::parse("npm:foo\\bar").is_err());
        assert!(ToolRequest::parse("npm:.").is_err());
        assert!(ToolRequest::parse("npm:..").is_err());
        assert!(ToolRequest::parse("npm:CON").is_err());
        assert!(ToolRequest::parse("npm:@scope/AUX").is_err());
        assert!(ToolRequest::parse(&format!("npm:{}", "a".repeat(215))).is_err());
    }

    #[test]
    fn accepts_safe_scoped_names_and_normalizes_case() {
        let request = ToolRequest::parse("npm:@Scope/Package_Name-1.2").unwrap();
        assert_eq!(request.backend, "npm:@scope/package_name-1.2");
        assert_eq!(request.spec, VersionSpec::Latest);
    }

    #[test]
    fn accepted_npm_names_map_to_safe_inventory_paths() {
        let request = ToolRequest::parse("npm:@Antfu/Ni").unwrap();
        assert_eq!(
            crate::dirs::sanitize_tool_id(&request.backend),
            std::path::PathBuf::from("npm/@antfu/ni")
        );
    }

    #[test]
    fn distribution_prefixes_strip_but_versions_stay_whole() {
        assert_eq!(strip_distribution_prefix("temurin-17.0.10"), "17.0.10");
        assert_eq!(strip_distribution_prefix("zulu-21"), "21");
        assert_eq!(strip_distribution_prefix("1.0-rc1"), "1.0-rc1");
        assert_eq!(strip_distribution_prefix("graalvm_community-21"), "21");
        assert_eq!(strip_distribution_prefix("sap_machine-17.0.10"), "17.0.10");
        assert_eq!(strip_distribution_prefix("_x-1"), "_x-1");
        assert_eq!(strip_distribution_prefix("lts"), "lts");
    }

    #[test]
    fn installed_match_prefers_complete_names_before_distribution_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let dirs =
            crate::dirs::Dirs::resolve_from(|_| Some(temp.path().display().to_string())).unwrap();
        let ctx = crate::backend::Ctx {
            cas: std::sync::Arc::new(crate::store::Cas::new(dirs.store.clone())),
            dirs,
            platform: crate::platform::Platform::current(),
            config: Default::default(),
            client: reqwest::Client::new(),
            show_progress: false,
        };
        for (tool, spec, installs, expected) in [
            ("rust", "local-dev", &["dev", "local-dev"][..], "local-dev"),
            (
                "rust",
                "vendor-dev",
                &["endor-dev", "vendor-dev"],
                "vendor-dev",
            ),
            (
                "rust",
                "1.98.0-local-dev",
                &["1.98.0-local-dev"],
                "1.98.0-local-dev",
            ),
            (
                "android-platforms",
                "android-36",
                &["36", "android-36", "android-36.1"],
                "android-36",
            ),
            (
                "android-platforms",
                "=android-36",
                &["android-36", "android-36.1"],
                "android-36",
            ),
            ("node", "20", &["20.11.1", "20.12.0"], "20.12.0"),
            ("go", "go-1.24", &["1.24.1"], "1.24.1"),
        ] {
            if tool == "rust" {
                for version in installs {
                    std::fs::create_dir_all(
                        ctx.dirs.rustup_home().join("toolchains").join(version),
                    )
                    .unwrap();
                }
            }
            let installed = installs
                .iter()
                .map(|version| version.to_string())
                .collect::<Vec<_>>();
            assert_eq!(
                installed_match(&ctx, tool, spec, false, &installed).as_deref(),
                Some(expected),
                "{tool}@{spec}",
            );
        }
    }

    #[test]
    fn version_strings_order_numerically_with_prereleases_first() {
        let mut versions: Vec<String> = [
            "20.20.2",
            "20.9.0",
            "3",
            "3.2.4",
            "1.0.0-rc.1",
            "1.0.0",
            "3.12.0",
            "3.12.0rc1",
            "21.0.5+11",
            "21.0.5",
            "1.0",
            "1.0-rc1",
            "stable",
            "1.80.0",
        ]
        .map(String::from)
        .to_vec();
        sort_installed_versions(&mut versions);
        assert_eq!(
            versions,
            [
                "1.0-rc1",
                "1.0",
                "1.0.0-rc.1",
                "1.0.0",
                "1.80.0",
                "3",
                "3.2.4",
                "3.12.0rc1",
                "3.12.0",
                "20.9.0",
                "20.20.2",
                "21.0.5",
                "21.0.5+11",
                "stable",
            ]
        );
        // The pick that motivated it: newest installed 20.x.
        let infos: Vec<_> = versions.iter().map(VersionInfo::stable).collect();
        let picked = select_version(&VersionSpec::parse("20"), &infos).unwrap();
        assert_eq!(picked.version, "20.20.2");
    }

    #[test]
    fn no_match_hint_names_the_actual_cause() {
        use crate::config::PrereleasePolicy;
        let versions = vec![
            vi("1.0.0", true, None),
            vi("2.0.0", true, None),
            vi("3.0.0-rc.1", false, None),
        ];
        let missing = no_match_hint(
            &VersionSpec::parse("99"),
            &versions,
            PrereleasePolicy::IfExplicit,
        );
        assert_eq!(missing, "no published version matches; the newest is 2.0.0");
        let only_pre = no_match_hint(
            &VersionSpec::parse("3"),
            &versions,
            PrereleasePolicy::IfExplicit,
        );
        assert!(only_pre.contains("only pre-releases match"), "{only_pre}");
        // Under `allow` a miss is a miss: blaming the policy would be wrong.
        let allowed = no_match_hint(&VersionSpec::parse("4"), &versions, PrereleasePolicy::Allow);
        assert!(
            allowed.starts_with("no published version matches"),
            "{allowed}"
        );
        assert!(
            no_match_hint(&VersionSpec::Latest, &[], PrereleasePolicy::Allow)
                .contains("no versions")
        );
    }

    fn vi(v: &str, stable: bool, lts: Option<&str>) -> VersionInfo {
        VersionInfo {
            version: v.into(),
            stable,
            lts: lts.map(String::from),
        }
    }

    #[test]
    fn select_exact_ignores_build_metadata_and_prefers_same_core() {
        let c = vec![
            vi("21.0.12+8", true, None),
            vi("21.0.12.1+1", true, None), // four-part PSU, not valid semver
            vi("21.0.13+4", true, None),
        ];
        // `21.0.12` is Exact; it must find the same-core `21.0.12+8` rather
        // than erroring or jumping to the four-part PSU.
        let sel = select_version(&VersionSpec::Exact("21.0.12".into()), &c).unwrap();
        assert_eq!(sel.version, "21.0.12+8");
    }

    #[test]
    fn select_exact_picks_highest_build_of_the_same_core() {
        let c = vec![vi("21.0.12+7", true, None), vi("21.0.12+8", true, None)];
        let sel = select_version(&VersionSpec::Exact("21.0.12".into()), &c).unwrap();
        assert_eq!(sel.version, "21.0.12+8");
    }

    #[test]
    fn select_exact_falls_back_to_dotted_prefix_for_four_part_versions() {
        // Only a PSU exists; the dotted-prefix tier still locates it.
        let c = vec![vi("21.0.12.1+1", true, None), vi("21.0.13+4", true, None)];
        let sel = select_version(&VersionSpec::Exact("21.0.12".into()), &c).unwrap();
        assert_eq!(sel.version, "21.0.12.1+1");
    }

    #[test]
    fn select_exact_matches_prerelease_build_and_rejects_unrelated() {
        let c = vec![
            vi("1.0.0-beta.1+sha.abc", false, None),
            vi("1.0.0", true, None),
            vi("2.0.0", true, None),
        ];
        let sel = select_version(&VersionSpec::Exact("1.0.0-beta.1".into()), &c).unwrap();
        assert_eq!(sel.version, "1.0.0-beta.1+sha.abc");
        assert!(select_version(&VersionSpec::Exact("3.0.0".into()), &c).is_none());
    }

    /// An identifier that names a candidate outright must beat a longer
    /// prefix-compatible sibling.
    ///
    /// Component-wise prefix matching makes `android-36` a prefix of
    /// `android-36.1`, and the newest-first scan therefore returned the latter
    /// even though a package literally called `android-36` exists and is a
    /// different API level. A project needing exactly API 36 silently compiled
    /// against 36.1.
    #[test]
    fn exact_identifier_beats_a_longer_prefix_sibling() {
        // Ordered as the Android manifest orders them: oldest first, so the
        // newest-first scan would reach `android-36.1` before `android-36`.
        let candidates = vec![
            vi("android-35", true, None),
            vi("android-36", true, None),
            vi("android-36.1", true, None),
        ];
        assert_eq!(
            select_version(&VersionSpec::parse("android-36"), &candidates)
                .unwrap()
                .version,
            "android-36"
        );
        // When the same text is NOT a published identifier, the dotted-component
        // scan still runs and still picks the newest match -- the pre-existing
        // behaviour, which this change must not disturb. (Prefix matching is
        // component-wise, so the probe has to be a whole component: `android-3`
        // would match nothing here even before the change.)
        let without_the_base = vec![
            vi("android-36.1", true, None),
            vi("android-36.2", true, None),
        ];
        assert_eq!(
            select_version(&VersionSpec::parse("android-36"), &without_the_base)
                .unwrap()
                .version,
            "android-36.2"
        );
        // And the more specific identifier is still reachable by name.
        assert_eq!(
            select_version(&VersionSpec::parse("android-36.1"), &candidates)
                .unwrap()
                .version,
            "android-36.1"
        );
    }

    /// `36.0` cannot reach API 36, and that is a catalogue fact, not a bug.
    ///
    /// Google publishes `android-36` and `android-36.1`; there is no
    /// `android-36.0`. Under numeric dotted comparison `36.0` is equal to `36`,
    /// but neither is a published identifier of this family (the identifiers all
    /// carry the `android-` namespace), so the only thing that can match is the
    /// prefix scan -- which finds nothing. Asserting this keeps a future "make
    /// 36.0 work" special case from being added silently.
    #[test]
    fn a_bare_numeric_selector_does_not_reach_a_namespaced_identifier() {
        let candidates = vec![vi("android-36", true, None), vi("android-36.1", true, None)];
        assert!(select_version(&VersionSpec::parse("36.0"), &candidates).is_none());
        assert!(select_version(&VersionSpec::parse("36"), &candidates).is_none());
    }

    /// A leading `=` pins verbatim and never falls back to a looser tier.
    #[test]
    fn pinned_specs_match_only_a_literal_published_version() {
        assert_eq!(
            VersionSpec::parse("=android-36"),
            VersionSpec::Pinned("android-36".into())
        );
        // Round-trips, so a pin written into a lock file re-reads as a pin.
        assert_eq!(VersionSpec::parse("=android-36").to_string(), "=android-36");
        // A lone `=` is not a pin; it stays whatever the ordinary rules say.
        assert_eq!(VersionSpec::parse("="), VersionSpec::Prefix("=".into()));

        let candidates = vec![
            vi("android-36", true, None),
            vi("android-36.1", true, None),
            vi("21.0.12.1+1", true, None),
        ];
        assert_eq!(
            select_version(&VersionSpec::parse("=android-36"), &candidates)
                .unwrap()
                .version,
            "android-36"
        );
        // Unlike `Exact`, a pin does not fall back to the dotted-prefix tier:
        // `21.0.12` resolves as Exact but must not resolve as a pin.
        assert_eq!(
            select_version(&VersionSpec::Exact("21.0.12".into()), &candidates)
                .unwrap()
                .version,
            "21.0.12.1+1"
        );
        assert!(select_version(&VersionSpec::parse("=21.0.12"), &candidates).is_none());
        assert!(select_version(&VersionSpec::parse("=android-37"), &candidates).is_none());
    }

    /// A pin is an explicit request, so it may reach a pre-release under the
    /// default policy -- without widening that policy for anything else.
    #[test]
    fn a_pin_counts_as_explicit_for_the_prerelease_policy() {
        let candidates = vec![
            vi("android-37.1", true, None),
            vi("android-37.2-beta3", false, None),
        ];
        for policy in [
            crate::config::PrereleasePolicy::IfExplicit,
            crate::config::PrereleasePolicy::Allow,
        ] {
            assert_eq!(
                select_version_with_prerelease(
                    &VersionSpec::parse("=android-37.2-beta3"),
                    &candidates,
                    policy,
                )
                .unwrap()
                .version,
                "android-37.2-beta3",
                "{policy:?}"
            );
        }
        // A bare `latest` under the default policy still stops at the stable one.
        assert_eq!(
            select_version_with_prerelease(
                &VersionSpec::Latest,
                &candidates,
                crate::config::PrereleasePolicy::IfExplicit,
            )
            .unwrap()
            .version,
            "android-37.1"
        );
        // `never` refuses the pin rather than silently downgrading it.
        assert!(select_version_with_prerelease(
            &VersionSpec::parse("=android-37.2-beta3"),
            &candidates,
            crate::config::PrereleasePolicy::Never,
        )
        .is_none());
    }

    #[test]
    fn select_prefix_picks_highest_match() {
        let c = vec![
            vi("20.10.0", true, None),
            vi("20.11.0", true, None),
            vi("20.11.1", true, None),
            vi("21.0.0", true, None),
        ];
        let sel = select_version(&VersionSpec::Prefix("20.11".into()), &c).unwrap();
        assert_eq!(sel.version, "20.11.1");
        let sel = select_version(&VersionSpec::Prefix("20".into()), &c).unwrap();
        assert_eq!(sel.version, "20.11.1");
    }

    #[test]
    fn npm_semver_ranges_select_the_highest_stable_match() {
        let candidates = vec![
            vi("18.20.0", true, None),
            vi("20.10.0", true, None),
            vi("22.4.1", true, None),
            vi("23.0.0-beta.1", false, None),
            vi("24.1.0", true, None),
        ];
        let range = VersionSpec::parse_range(">=20 <23").unwrap();
        assert_eq!(
            select_version(&range, &candidates).unwrap().version,
            "22.4.1"
        );
        let alternative = VersionSpec::parse_range("^18.0.0 || >=24").unwrap();
        assert_eq!(
            select_version(&alternative, &candidates).unwrap().version,
            "24.1.0"
        );
        assert!(VersionSpec::parse_range("not a range").is_err());
    }

    #[test]
    fn prerelease_policy_controls_implicit_and_explicit_selection() {
        let candidates = vec![vi("1.0.0", true, None), vi("1.1.0-beta.1", false, None)];
        assert_eq!(
            select_version_with_prerelease(
                &VersionSpec::Latest,
                &candidates,
                crate::config::PrereleasePolicy::IfExplicit,
            )
            .unwrap()
            .version,
            "1.0.0"
        );
        assert_eq!(
            select_version_with_prerelease(
                &VersionSpec::Latest,
                &candidates,
                crate::config::PrereleasePolicy::Allow,
            )
            .unwrap()
            .version,
            "1.1.0-beta.1"
        );
        assert!(select_version_with_prerelease(
            &VersionSpec::Exact("1.1.0-beta.1".into()),
            &candidates,
            crate::config::PrereleasePolicy::Never,
        )
        .is_none());
    }

    #[test]
    fn select_latest_and_lts() {
        let c = vec![
            vi("18.20.0", true, Some("hydrogen")),
            vi("20.11.1", true, Some("iron")),
            vi("21.6.0", true, None),
            vi("22.0.0-nightly", false, None),
        ];
        assert_eq!(
            select_version(&VersionSpec::Latest, &c).unwrap().version,
            "21.6.0"
        );
        assert_eq!(
            select_version(&VersionSpec::Lts(None), &c).unwrap().version,
            "20.11.1"
        );
        assert_eq!(
            select_version(&VersionSpec::Lts(Some("hydrogen".into())), &c)
                .unwrap()
                .version,
            "18.20.0"
        );
    }
}

#[cfg(test)]
mod precedence_range_transport_tests {
    use super::*;
    #[test]
    fn explicit_ranges_survive_tool_and_deps_string_transport() {
        for text in [
            ">=20 <23", "^22.0.0", "20 || 22", "~22.1.0", "22.x", "22.*", "22.1.X",
        ] {
            assert!(matches!(VersionSpec::parse(text), VersionSpec::Range(_)));
            assert_eq!(
                VersionSpec::parse(text),
                VersionSpec::parse_range(text).unwrap()
            );
        }
        assert_eq!(VersionSpec::parse("22"), VersionSpec::Prefix("22".into()));
        assert_eq!(VersionSpec::parse("lts/*"), VersionSpec::Lts(None));
    }
}
