//! The effective npm install policy that decides whether dev dependencies land.
//!
//! npm does not read `NODE_ENV`/`omit` at one place: the `omit` default comes
//! from `NODE_ENV`, the environment overrides `.npmrc`, and `include`/`only`/
//! `production` rewrite the final list. Reproducing that by hand in the install
//! fingerprint, the runner and `--verify` is how those three drifted: a member
//! installed under `NODE_ENV=production` was reported fresh after the variable
//! was unset, because the fingerprint only looked at the declared `[deps].env`.
//!
//! This module mirrors `buildOmitList` from `@npmcli/config` (npm 11.16.0) once,
//! so all three callers ask the same question of the same inputs:
//!
//! * the environment the child will actually see -- inherited values first, the
//!   plan's declared `[deps].env` applied on top (an empty declared value is a
//!   real override: npm then ignores the variable and falls through to `.npmrc`);
//! * the `.npmrc` files npm reads, lowest precedence first, with the environment
//!   overriding them.
//!
//! Only the settings that decide dependency types are modelled. Registry and
//! credential settings are handled by `package_sources`, and build-script
//! permission is a plan argument rather than npm config.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The effective npm configuration that decides whether dev dependencies are installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NpmInstallPolicy {
    node_env: Option<String>,
    workspace_filter: bool,
    /// The final `omit` list after `include`/`production`/`only` rewrites.
    omit: Vec<String>,
    include: Vec<String>,
    production: Option<String>,
    only: Option<String>,
    also: Option<String>,
    dev: Option<String>,
    optional: Option<String>,
}

impl NpmInstallPolicy {
    /// Resolve the policy from the effective child environment and the `.npmrc`
    /// files npm reads.
    ///
    /// `env` must already have the plan's declared values applied over the
    /// inherited ones. `npmrc` lists files in npm's precedence order, lowest
    /// first (user config, then the project/workspace-root config).
    pub fn resolve(env: &BTreeMap<String, String>, npmrc: &[PathBuf]) -> Self {
        let files: Vec<BTreeMap<String, Vec<String>>> =
            npmrc.iter().map(|path| read_ini(path)).collect();

        let env_value = |key: &str| {
            env_config(env, key)
                .filter(|value| !value.is_empty())
                .cloned()
        };
        let npmrc_values = |key: &str| files.iter().rev().find_map(|file| file.get(key).cloned());

        // npm's `omit` default is `['dev']` only when NODE_ENV is exactly
        // `production`; an explicitly configured `omit` (even empty) replaces it.
        let node_env = env.get("NODE_ENV").cloned();
        let configured_omit = if let Some(value) = env_value("omit") {
            Some(split_env_list(&value))
        } else {
            npmrc_values("omit").map(|values| split_npmrc_list(&values))
        };
        let default_omit = if node_env.as_deref() == Some("production") {
            vec!["dev".to_string()]
        } else {
            Vec::new()
        };
        let mut omit = configured_omit.unwrap_or(default_omit);
        let mut include = if let Some(value) = env_value("include") {
            split_env_list(&value)
        } else {
            npmrc_values("include")
                .map(|values| split_npmrc_list(&values))
                .unwrap_or_default()
        };

        let production = env_value("production").or_else(|| scalar(&npmrc_values("production")));
        let only = env_value("only").or_else(|| scalar(&npmrc_values("only")));
        let also = env_value("also").or_else(|| scalar(&npmrc_values("also")));
        let dev = env_value("dev").or_else(|| scalar(&npmrc_values("dev")));
        let optional = env_value("optional").or_else(|| scalar(&npmrc_values("optional")));

        if matches!(only.as_deref(), Some("prod" | "production")) || truthy(&production) {
            omit.push("dev".to_string());
        } else if production.as_deref() == Some("false") {
            include.push("dev".to_string());
        }
        if also
            .as_deref()
            .is_some_and(|value| value.starts_with("dev"))
        {
            include.push("dev".to_string());
        }
        if truthy(&dev) {
            include.push("dev".to_string());
        }
        if optional.as_deref() == Some("false") {
            omit.push("optional".to_string());
        } else if optional.is_some() && truthy(&optional) {
            include.push("optional".to_string());
        }

        dedupe(&mut omit);
        dedupe(&mut include);
        omit.retain(|kind| !include.contains(kind));

        Self {
            node_env,
            workspace_filter: ["workspace", "workspaces"]
                .into_iter()
                .any(|key| env_value(key).is_some() || npmrc_values(key).is_some()),
            omit,
            include,
            production,
            only,
            also,
            dev,
            optional,
        }
    }

    /// Whether this policy leaves `devDependencies` out of the installed tree.
    pub fn omits_dev(&self) -> bool {
        self.omit.iter().any(|kind| kind == "dev")
    }

    /// A root install has no CLI member list to override a configured filter.
    pub fn has_workspace_filter(&self) -> bool {
        self.workspace_filter
    }

    /// A stable string for the install fingerprint.
    ///
    /// `NODE_ENV` is included even when it does not change `omit`: npm exports
    /// it to lifecycle scripts, and the review that found the stale-reuse bug
    /// asked for the inherited value to be part of the lightweight fingerprint.
    pub fn fingerprint(&self) -> String {
        let opt = |value: &Option<String>| value.clone().unwrap_or_default();
        format!(
            "node_env={};omit={};include={};production={};only={};also={};dev={};optional={}",
            opt(&self.node_env),
            self.omit.join(","),
            self.include.join(","),
            opt(&self.production),
            opt(&self.only),
            opt(&self.also),
            opt(&self.dev),
            opt(&self.optional),
        )
    }
}

/// Look up an npm config key in the effective environment.
///
/// npm strips a case-insensitive `npm_config_` prefix, turns internal `_` into
/// `-` and lowercases the rest. An exact lowercase spelling wins so a declared
/// `npm_config_omit` overrides an inherited `NPM_CONFIG_OMIT` rather than the
/// two racing in map order.
fn env_config<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a String> {
    if let Some(value) = env.get(&format!("npm_config_{key}")) {
        return Some(value);
    }
    env.iter().find_map(|(name, value)| {
        let lower = name.to_ascii_lowercase();
        let rest = lower.strip_prefix("npm_config_")?;
        let normalized = rest.replace('_', "-");
        (normalized == key).then_some(value)
    })
}

/// npm splits list-valued environment variables on a double newline, not on
/// commas. `npm_config_omit=dev,optional` is therefore one literal category
/// that matches nothing, which is why it must not be split here.
fn split_env_list(value: &str) -> Vec<String> {
    value
        .split("\n\n")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// A repeated `.npmrc` key is an array; each element still uses npm's list
/// split. A single empty value stays as one empty element so an explicit
/// `omit=` suppresses the `NODE_ENV` default instead of being dropped.
fn split_npmrc_list(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let parts: Vec<String> = value
            .split("\n\n")
            .map(str::trim)
            .map(str::to_string)
            .collect();
        if parts.len() == 1 && parts[0].is_empty() {
            out.push(String::new());
        } else {
            out.extend(parts.into_iter().filter(|part| !part.is_empty()));
        }
    }
    out
}

fn scalar(values: &Option<Vec<String>>) -> Option<String> {
    // Keep an explicit empty value: npm's Boolean coercion treats `production=`
    // in an `.npmrc` as true, unlike an empty environment variable, which is
    // skipped before it reaches the config.
    values.as_ref().and_then(|values| values.last().cloned())
}

/// npm's Boolean coercion: only the literal `false` is false. Any other
/// non-empty string (`FALSE`, `0`, `no`) is truthy.
fn truthy(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|value| value != "false")
}

fn dedupe(values: &mut Vec<String>) {
    let mut seen = std::collections::BTreeSet::new();
    values.retain(|value| seen.insert(value.clone()));
}

/// Read the subset of an ini-style `.npmrc` this module needs.
fn read_ini(path: &Path) -> BTreeMap<String, Vec<String>> {
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return values;
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_end_matches("[]").to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let value = value.trim().trim_matches(&['"', '\''][..]).to_string();
        values.entry(key).or_default().push(value);
    }
    values
}

#[cfg(test)]
mod tests {
    use super::NpmInstallPolicy;
    use std::collections::BTreeMap;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn omits(env: BTreeMap<String, String>) -> bool {
        NpmInstallPolicy::resolve(&env, &[]).omits_dev()
    }

    #[test]
    fn inherited_node_env_production_omits_dev() {
        assert!(omits(env(&[("NODE_ENV", "production")])));
    }

    #[test]
    fn unset_or_differently_cased_node_env_keeps_dev() {
        assert!(!omits(env(&[])));
        assert!(!omits(env(&[("NODE_ENV", "PRODUCTION")])));
        assert!(!omits(env(&[("NODE_ENV", "Production")])));
        assert!(!omits(env(&[("NODE_ENV", "production ")])));
    }

    #[test]
    fn explicit_omit_dev_omits_and_empty_override_clears_it() {
        assert!(omits(env(&[("npm_config_omit", "dev")])));
        // A declared empty value overrides the inherited variable; npm then
        // treats the variable as unset and there is no `.npmrc` to fall back to.
        assert!(!omits(env(&[("npm_config_omit", "")])));
        assert!(!omits(env(&[("NPM_CONFIG_OMIT", "")])));
    }

    #[test]
    fn a_comma_is_not_a_list_separator() {
        // npm splits list env values on a double newline; `dev,optional` is one
        // literal category, so dev is not omitted.
        assert!(!omits(env(&[("npm_config_omit", "dev,optional")])));
        assert!(omits(env(&[("npm_config_omit", "dev\n\noptional")])));
    }

    #[test]
    fn production_false_clears_an_explicit_omit() {
        assert!(!omits(env(&[
            ("npm_config_omit", "dev"),
            ("npm_config_production", "false"),
        ])));
        // Only the literal `false` is false.
        assert!(omits(env(&[
            ("npm_config_omit", "dev"),
            ("npm_config_production", "FALSE"),
        ])));
    }

    #[test]
    fn include_and_only_rewrite_the_final_list() {
        assert!(!omits(env(&[
            ("npm_config_omit", "dev"),
            ("npm_config_include", "dev"),
        ])));
        assert!(!omits(env(&[
            ("NODE_ENV", "production"),
            ("npm_config_include", "dev"),
        ])));
        assert!(omits(env(&[("npm_config_only", "production")])));
        assert!(!omits(env(&[("npm_config_only", "dev")])));
    }

    #[test]
    fn npmrc_omit_is_read_and_an_empty_value_suppresses_node_env() {
        let temp = tempfile::tempdir().unwrap();
        let rc = temp.path().join(".npmrc");

        std::fs::write(&rc, "omit=dev\n").unwrap();
        assert!(NpmInstallPolicy::resolve(&env(&[]), std::slice::from_ref(&rc)).omits_dev());

        std::fs::write(&rc, "omit=\n").unwrap();
        assert!(!NpmInstallPolicy::resolve(
            &env(&[("NODE_ENV", "production")]),
            std::slice::from_ref(&rc)
        )
        .omits_dev());
    }

    #[test]
    fn an_empty_environment_value_falls_through_to_npmrc() {
        // npm's environment loader skips empty values, so `.npmrc` still applies.
        // This is what makes an empty declared override clear an inherited
        // value but not a project `.npmrc` setting.
        let temp = tempfile::tempdir().unwrap();
        let rc = temp.path().join(".npmrc");
        std::fs::write(&rc, "omit=dev\n").unwrap();
        assert!(NpmInstallPolicy::resolve(
            &env(&[("npm_config_omit", "")]),
            std::slice::from_ref(&rc)
        )
        .omits_dev());
    }

    #[test]
    fn the_fingerprint_tracks_the_inherited_node_env() {
        let with = NpmInstallPolicy::resolve(&env(&[("NODE_ENV", "production")]), &[]);
        let without = NpmInstallPolicy::resolve(&env(&[]), &[]);
        assert_ne!(with.fingerprint(), without.fingerprint());
        assert!(with.omits_dev());
        assert!(!without.omits_dev());
    }
}
