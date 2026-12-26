# SDK sources and project registries

osdk has two independent network-selection mechanisms. They must not be conflated:

| Mechanism | What it obtains | Configuration | Decision point | Consumer retries |
| --- | --- | --- | --- | --- |
| SDK/tool source | Artifacts and release metadata for Node, Go, Python, manager binaries, `npm:<package>`, and others | `[sources]`, `[sources.<tool>]`, `--source` | before backend resolution and installation | artifact URLs may fail over; an external manager that has started is never rerun |
| Project dependency registry | npm-compatible packages resolved by npm/pnpm/Yarn/Bun/Deno project commands | `[registries.npm]` plus native manager configuration | before `osdk exec` or a shim starts the manager | an eligible invocation makes at most one launch attempt after selection; if every candidate is unhealthy, no launch is attempted |

The source for `osdk install pnpm@11` determines where pnpm itself comes from. The registry for a later `pnpm install` determines where project dependencies are resolved. `--source` never rewrites the project registry.

## SDK source ranking

[`effective_sources`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs) starts with backend defaults, removes disabled entries, adds custom sources (a matching id replaces a built-in), drops `enabled=false`, and sorts by ascending `priority`.

`effective_sources_with_env` folds a mirror taken from the environment on top of
that. A backend declares its own native variables through `Backend::env_mirror`
(rustup's `RUSTUP_DIST_SERVER` / `RUSTUP_UPDATE_ROOT`, go's `GOPROXY`) and its own
endpoint rule through `Backend::validate_env_endpoint`. The first non-empty
variable in declaration order wins and is validated before it enters the pool, so
a malformed value is reported as a configuration problem rather than as an
unreachable mirror. A value that validates joins the candidates under the
reserved id `env`, as `SourceKind::Custom` with `forward_credentials = false` and
`priority = 1`; a value equal to an existing candidate's endpoint is not added
twice, so one host is never probed twice. Under `mode = "env"` that candidate
replaces the list outright and a missing or invalid value is an error.

The environment mirror is folded in before pin handling. In `auto` mode, a
matching pin or `--source` takes priority. In `env` mode only `env` can match.
The reserved id `env` never appears in a per-tool `custom` list, so Go's
private-module narrowing (its `retain` keeps only custom and pinned ids) still
excludes the ambient candidate, and a private module path is not sent to a public
proxy just because `GOPROXY` is set. `refresh` probes the same set that selection
ranks; otherwise the candidate-set fingerprint would never match and the cache
would always be invalid. See
[`source/env.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/env.rs).

[`ranked_source_list`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs) then applies this algorithm:

1. A configured pin or one-shot `--source` moves the matching source first and keeps the other candidates as fallbacks. The one-shot key uses the supplied tool name, so use the canonical backend ID. Only a one-shot preference missing from a nonempty candidate list after backend filtering triggers a warning. Resolution and installation share that warning.
2. Offline mode skips probes; it reuses a cached order only when the candidate-set fingerprint matches, otherwise it uses priority order.
3. `ordered` and `pinned` selection also use that order directly.
4. `auto` first reads the per-tool probe cache; it is usable only when every cached result is within the TTL. Cache schema 2 also validates a candidate-set fingerprint, so URL, order, priority, enabled-state, credential-forwarding, or header changes cannot reuse stale results; header values are stored only as hashes.
5. When stale, all sources are probed concurrently, each bounded by `probe_timeout_ms`, reading at most about 1 MiB.
6. Successful probes are sorted by the composite score `throughput - ttfb_ms` in descending order. Failed probes are appended, so real downloads can still use them as final fallbacks.

Each backend owns metadata lookup and artifact URL construction, so a source must actually implement that backend's expected layout. The shared pipeline performs a complete candidate attempt in URL order; one URL gets up to three transient-error attempts, then a download, checksum/attestation, extraction, or required-subdirectory failure moves to the next URL. A successful probe proves neither target-artifact availability nor integrity. Zig and Gradle merge ranked indexes and rebase their absolute artifact URLs; Conda queries and solves per source base, then verifies each candidate package URL against repodata SHA-256. See [`source/select.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs) and [`pipeline/mod.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs).

Explicit `Source.headers` applies to metadata requests and source probes made by
osdk and is independent of `forward_credentials`. Headers are attached only when
the initial URL has the configured index/download origin, survive same-origin
redirects, and are permanently stripped after the first cross-origin redirect.
Only hashes of header values participate in metadata/probe cache identity; clear
values are not persisted. The managed npm/pnpm delegates receive only a registry
override inside an otherwise empty osdk-owned configuration, so `npm:<package>`
package fetches do not forward `Source.headers`. Project operations may use native trusted configuration;
global npm-tool installs remain anonymous: discarded user credentials alone do not block
public packages, while private/scoped policy still fails closed. See [npm tools](/en/guide/tools/npm#sources-and-shared-storage).
Go command tools delegate a configured native policy to Go. With osdk-managed sources, if custom sources exist, only those
custom candidates (plus an explicitly pinned candidate) are ranked, so a private
module path is not sent to public default proxies. Custom headers are rejected
because `go install` cannot enforce osdk's per-request forwarding policy. For osdk-managed sources, a fresh
resolution joins the preferred and remaining candidates with `|` as one GOPROXY,
letting Go perform download failover inside one provider invocation; lock replay
uses current native settings when present, otherwise restoring the recorded primary proxy; it never compares local policy fingerprints. Cargo Registry selection instead reads
the sparse `config.json` and probes the exact `.crate` URL before fixing source
identity, avoiding a rerun after build scripts may have started. `pypi:` lists
versions anonymously on the selected native index when configured. For uv it
merges only user and system settings, concatenating additional indexes with scalar precedence.
Discovery follows first-index order and installation receives the same default/extra set;
project and explicit package-only indexes do not participate. With no native index, it
probes the requested project page and injects the winner as uv/pip's default index.

## Explicit sources for installed tools

Dynamic fast reuse checks the current pin or `--source` against local provenance first. Cargo compares the exact sparse index. Synthetic project npm installs compare the registry and include the selected registry in their install identities. Global npm installs use their own registry preflight and keep their existing install identity. Conda records solved channels and checks their source base. Go tools with an explicit pin or `--source` compare the install identity’s `proxy` with the selected source. Missing or different provenance enters normal resolution and installation. Matching installs remain reusable offline. A failed new source leaves the old install and completion marker intact.

## Project registry preflight

The planner lives in [`package_registry.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/package_registry.rs), called by [`package_sources::apply`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/package_sources.rs). It handles only an explicit allow-list of commands that may fetch npm packages and first identifies the manager family. An unknown Yarn major is conservatively passed through.

Direct-shim ownership and shim generation share one Corepack command mapping:
`npm`/`npx`, `pnpm`/`pnpx`, and `yarn`/`yarnpkg`. A valid independent backend
selection wins; otherwise routing falls back to an existing Corepack launcher in
the selected Node installation. Node does not count these names as its own
commands, so `reshim` cannot delete a newly generated independent-manager shim as
a conflict. npm and pnpm reached through Node/Corepack still enter registry
planning; a Yarn major cannot be inferred from the Node version, so it is passed
through conservatively.

Eligible invocations without a native source policy or explicit default perform fresh concurrent anonymous probes; it does not reuse the SDK-source probe cache. The endpoint is the standard npm-compatible `<base>/-/ping` and must return a successful status plus a non-empty JSON object no larger than 64 KiB. Each request has a bounded timeout. The redirect chain may contain at most three URLs, meaning at most two redirects are followed, and it must remain on the original HTTPS origin with no downgrade, cross-origin target, URL credentials, or loop. Probes send no registry token, cookie, or Authorization extracted from native configuration. Ordinary system HTTP(S) proxy settings still apply.

Candidate selection is intentionally precise:

- Explicit `[registries.npm].urls` is the complete candidate set. Project configuration replaces the user-level block, preserves order, and chooses the first healthy entry.
- Native source declarations, including public registries, bypass automatic mirror selection. An explicit `default` follows `settings.precedence.packages`; process environment and CLI source choices remain authoritative.
- Only a purely built-in set chooses the lowest-latency healthy endpoint.
- URLs are normalized and deduplicated.

The selected URL is injected only into the requested command using its native variable: npm `npm_config_registry`, pnpm 10/11 `npm_config_registry` + `pnpm_config_registry`, Yarn Classic `YARN_REGISTRY`, Yarn Berry `YARN_NPM_REGISTRY_SERVER`, Bun `BUN_CONFIG_REGISTRY`, or Deno `NPM_CONFIG_REGISTRY`.

## Single-launch and fail-closed behavior

For an eligible invocation that actually enters registry preflight, osdk makes at most one manager launch attempt after selecting a healthy candidate and never retries after launch; if every candidate is unhealthy, no launch is attempted. Process creation itself can still fail. Conservative pass-through invocations do not enter this fail-closed preflight path.

[`exec_cmd`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands/install.rs) launches the manager once after `package_sources::apply` succeeds. On Unix it flushes stdout and stderr, then replaces the current process with `CommandExt::exec()`. On Windows it launches the manager and waits with `Command::status()`. The direct-shim path runs the same planner before the sole `exec` in [`osdk-shim::real_main`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-shim/src/main.rs). `RegistryPlan::Unavailable` becomes an error before startup. The caller observes the manager's exit status directly. Unix `osdk exec` integration tests cover:

- [`exec_registry_fallback_injects_only_the_manager_variable_and_runs_once`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs): with an unhealthy primary and healthy fallback, each manager writes exactly one call marker;
- [`exec_registry_never_retries_a_failed_manager_command`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs): a manager exiting 42 still writes one marker only;
- [`exec_registry_all_unavailable_starts_no_manager_process`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs): all probes fail, no marker exists, and the error says the command was not started;
- planner test [`all_failed_candidates_are_unavailable`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/package_registry.rs): all failed probes produce `Unavailable`. The shim's single-launch property follows from control-flow inspection; these integration tests do not exercise the direct shim or Windows paths.

## Conservative pass-through and limits

For automatic mirror selection, the manager is passed through without probing, injection, or argument/config rewriting when there is an explicit registry CLI argument, an existing relevant registry environment variable, a strict offline flag, a command outside the network allow-list, an explicit cwd/config argument whose context cannot be reproduced safely, unreadable native configuration, a private or unknown registry, any scoped registry, authentication/TLS/native-proxy policy, or an unknown Yarn major. If osdk cannot establish “anonymous, public, and free of scope/auth policy,” it does not optimize.

A healthy registry proves only that its anonymous metadata endpoint works. Absolute tarball or Git URLs in lockfiles or metadata, local files, workspaces, Git dependencies, Deno JSR, and ordinary URL imports may bypass the selected default registry. osdk neither parses nor rewrites lockfiles and does not proxy credentials. An install pinned to a dead absolute URL may therefore fail, and it is never rerun after the manager starts even if another registry is healthy. The complete design boundary is documented in [`docs/package-registry-design.md`](https://github.com/lejunyang/one-sdk/blob/main/docs/package-registry-design.md).

Explicit canonical overrides use the shared adapter across exec, shim and deps. The `osdk` policy changes only supported default/index values; it leaves scope routing, native authentication and interpolation to the manager. Native attribution is deliberately reported as delegated when the exact winning file cannot be established. See [package source configuration](/en/guide/project/deps#package-sources-and-native-precedence).


Tool source ordering, conflict handling, per-ecosystem overrides and uv discovery boundaries are defined in [package-manager precedence](../guide/tools/package-managers#configurable-declaration-precedence). Explain output reuses tool selection evidence; fingerprint input files are not an effective native discovery chain.

PyPI native discovery is triggered by index declarations only. Credential files and keyring settings do not select a source when no index is configured.

uv source discovery extracts index addresses only; execution modes belong to the installer. Named-index name= prefixes are removed at the URL boundary.

The global Python tool Managed install branch overrides inherited PIP_EXTRA_INDEX_URL, UV_INDEX, and UV_EXTRA_INDEX_URL. Discovery and installation share the controlled default index without clearing unrelated execution variables.

The installer boundary refuses to translate uv first-index sets into pip extra-index search. stdlib accepts a single default only; native uv multi-index sets require uv.

uv environment and file indexes merge as one ordered definition list by name. Name, URL and default/explicit survive until replacement is complete, so overridden endpoints cannot reappear during flattening.
