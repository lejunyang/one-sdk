# Container Runtimes, Registries, and Native Operations

osdk can inspect Docker Engine, containerd, and Docker Buildx without changing
their configuration or storage. It can also test OCI registries anonymously,
benchmark and rank mirrors, produce a read-only native mirror plan, or safely
write one ready plan after confirmation. It can hand an image pull to one
selected native runtime and preview narrowly scoped cleanup. osdk does not own
an OCI store.

## Diagnose runtimes and builders

```bash
osdk container doctor
osdk container doctor --runtime docker
osdk container doctor --runtime containerd
osdk container doctor --runtime docker --builder team-builder
osdk container doctor --json
```

The default runtime comes from effective `container.runtime` configuration.
With `auto`, osdk probes Docker first and containerd second, then chooses by
diagnosed state: healthy, degraded, client-only, permission-denied,
unreachable, unsupported-version, then not-installed. Docker wins equal-status
ties. Selection is based on the probes, not on whether a binary merely exists.

Buildx is reported separately because a builder is not the selected runtime.
Auto and explicit Docker diagnostics inspect the configured/current Buildx
builder. Explicit containerd diagnostics skip Buildx unless `--builder NAME` is
provided. Builder inspection never uses `--bootstrap`, so it does not start a
stopped builder.

Human output starts with the selected runtime and its status, followed by typed
facts already obtained by the same probe. Docker reports versions, context kind,
daemon platform, rootless/Desktop state, and ordered mirror origins. containerd
reports version and registry-configuration state. Buildx reports driver and
ordinal-only node status, versions, redacted endpoint origins, and platforms.

`--json` emits a deterministic schema-version-2 object containing the selected
report, every runtime report attempted during auto selection, and the separate
optional builder report. It omits context, builder and node names, containerd
namespaces and config paths, and endpoint paths or queries. Field names and enum
values remain English regardless of `--lang`.
Add `--check` when the command is a health gate: the report is still emitted,
then the command exits nonzero unless the selected runtime and every inspected
builder are `healthy`.

### Linux permissions and rootless Docker

When the selected Docker runtime or Docker cache returns `permission-denied`,
human-readable doctor/cache output presents two mutually exclusive paths. JSON
retains the stable typed status and does not embed environment-specific commands:

- **Prefer rootless Docker**: the daemon, socket, configuration, and service
  belong to the current user, and osdk remains unprivileged.
- **Use the `docker` group only on a trusted rootful host**: run
  `sudo usermod -aG docker "$USER"`, then fully sign out and back in. The group
  provides root-equivalent host access through Docker; it is not a
  least-privilege grant for a shared machine.

Do not make the socket world-writable and do not turn routine commands into
`sudo osdk`. The latter runs the whole osdk process as root and may switch to
root's osdk config, data/cache, trust records, and Docker context/credentials.
For rootless Docker it may target a different rootful daemon instead.

If rootless Docker is not installed, use Docker's setup tool to check the host
first. A failed check commonly requires an administrator to provide
`newuidmap`/`newgidmap` and ranges in `/etc/subuid` and `/etc/subgid`; package
names are distribution-specific:

```bash
dockerd-rootless-setuptool.sh check
dockerd-rootless-setuptool.sh install
systemctl --user enable --now docker   # with a systemd user service
```

The setup tool normally creates a `rootless` context. Clear a stale
`DOCKER_HOST` that would override context selection, select the context, and
verify it. If no context was created, point the current shell at the user socket
instead:

```bash
unset DOCKER_HOST
docker context use rootless
docker info --format '{{json .SecurityOptions}}'

# Use this instead when there is no rootless context; do not combine both:
export DOCKER_HOST="unix://${XDG_RUNTIME_DIR}/docker.sock"
```

Rootless dockerd reads
`${XDG_CONFIG_HOME:-$HOME/.config}/docker/daemon.json`, not
`/etc/docker/daemon.json`. Mirror apply requires that exact path and an existing
parent directory. osdk still leaves the restart to the user:

```bash
rootless_docker_config="${XDG_CONFIG_HOME:-$HOME/.config}/docker/daemon.json"
mkdir -p "$(dirname "$rootless_docker_config")"
osdk container mirrors plan docker.io --runtime docker \
  --native-config "$rootless_docker_config"
osdk container mirrors apply docker.io --runtime docker \
  --native-config "$rootless_docker_config"
systemctl --user restart docker
```

If `docker info` already reports `rootless`, do not join the `docker` group;
repair the user service, context, or `DOCKER_HOST`. Rootless Docker limitations
around privileged containers, devices, low ports, host-network semantics, and
cgroup resource controls come from Docker and host configuration. osdk currently
only diagnoses, pulls, inspects caches, configures mirrors, and performs bounded
pruning; it does not broaden those privileges.

## Inspect native cache usage

```bash
osdk container cache status
osdk container cache status --runtime docker
osdk container cache status --runtime buildkit
osdk container cache status --runtime buildkit --builder team-builder
osdk container cache status --runtime containerd --json
```

`docker` runs Docker's aggregate `system df` interface. `buildkit` uses the
selected Buildx builder and its documented JSON `du` interface; this requires
Buildx 0.28 or newer. `containerd` returns a structured `unsupported` result:
containerd has no single stable aggregate cache-status contract comparable to
those interfaces. osdk does not approximate one by scanning containerd's
private content, snapshot, or metadata stores.
`--builder NAME` overrides the configured builder for cache status just as it
does for doctor; it affects the BuildKit query and is otherwise ignored.

For `auto`, osdk selects Docker because it is the only runtime candidate with a
supported aggregate cache contract. This preserves an actionable Docker state
such as `permission-denied` instead of replacing it with containerd's guaranteed
`unsupported`. Select `--runtime buildkit` when you specifically want builder
cache usage, or explicit `containerd` when you need its typed unsupported result.

Cache JSON is the native-cache schema version 1. It contains only typed
categories, counts, byte totals, reclaimable bytes, status, owner, and redacted
command evidence. Native object IDs, descriptions, builder names, command
output, credentials, and private paths are excluded.
With `--check`, the report is emitted first and the command exits nonzero unless
its status is `available`.

## Pull an image with the selected native runtime

```text
osdk container pull IMAGE
  [--runtime auto|docker|containerd]
  [--platform OS/ARCH[/VARIANT]]
  [--address ADDRESS --namespace NAMESPACE]
```

```bash
# Use the effective container runtime and platform.
osdk container pull ubuntu:24.04

# Pin both the owner and requested image platform.
osdk container pull ghcr.io/example/tool:1.0 \
  --runtime containerd --platform linux/amd64 \
  --address unix:///run/containerd/containerd.sock --namespace default
```

Runtime and platform default to the effective `[container]` configuration.
With `--runtime auto`, osdk performs one bounded, read-only resolution across
Docker and containerd and deterministically selects one owner. It then launches
exactly one native foreground pull. Once that command starts there is no
fallback to the other runtime, so an authentication, network, or pull failure is
reported by the owner that actually ran.

`--offline` rejects the pull before runtime resolution or native launch.

Explicit `--runtime containerd` requires both `--address` and `--namespace`; the
two selectors must always be supplied together. With `--runtime auto`, they are
required only if containerd wins selection—Docker can proceed without them.
On Unix, osdk accepts a canonical `unix:///path/to/containerd.sock` endpoint and
renders the native `/path/to/containerd.sock` argument expected by `ctr`;
reports continue to classify and redact the typed URL.

The native child inherits stdio and osdk waits for it. Docker receives a direct
`docker image pull`; containerd receives a direct `ctr --address ADDRESS
--namespace NAMESPACE images pull`. osdk returns the child's direct exit code,
or a normalized `128 + signal` when the child terminates by signal on Unix. It
does not download image layers itself, create an OCI content store, or copy an
image between runtimes.

## Preview and execute scoped native cleanup

```text
osdk container prune
  --runtime docker|buildkit|containerd
  --scope images|build-cache
  [--context NAME]
  [--builder NAME]
  [--execute]
  [--accept-preview SHA256_ID]
  [--json]
```

Only two runtime/scope pairs are supported:

| Runtime and scope | Exact target | Cleanup boundary |
| --- | --- | --- |
| `--runtime docker --scope images` | The Docker context discovered by osdk; `--context NAME` selects it for discovery and display | Dangling images only; execution requires a directly addressable local Unix socket or Windows named pipe without context-held TLS material |
| `--runtime buildkit --scope build-cache` | The Buildx builder discovered from `--builder`, effective configuration, or the current builder | Preview only; unused build cache for that one builder |

`containerd` has no accepted scope pairing, although `--scope` remains required
by the common syntax. With either scope, a selector-free request without
execution flags returns the typed unsupported result. `--context`, `--builder`,
`--execute`, and `--accept-preview` are rejected for containerd. Crossed pairs
such as Docker build cache or BuildKit images are also rejected. There is no
`all` or `system` scope, and pruning never includes containers, volumes,
networks, the osdk CAS, or a runtime's implementation-private store.
`--context` is Docker-only and `--builder` is BuildKit-only.

The default invocation performs bounded read-only discovery and prints a
preview. Keep the exact target and warning visible while reviewing it:

```bash
osdk container prune --runtime docker --scope images --context desktop-linux
osdk container prune --runtime buildkit --scope build-cache --builder team-builder
```

The preview reports a deterministic `sha256:` ID bound to the operation owner,
scope, exact context or builder, warning, and a secret-safe fingerprint of the
Docker endpoint or Buildx driver/node endpoint topology. Docker execution uses
the exact raw local endpoint captured during discovery via `docker --host`; the
context name is display metadata only. Remote/SSH/TCP/TLS contexts and Docker
Desktop targets are rejected because direct `--host` invocation cannot safely
reproduce their context-held connection behavior. To apply that same preview, add
both execution gates and then approve the execution prompt:

Use `--json` on a preview to emit this schema-version-2 object directly. JSON is
preview-only and conflicts with `--execute`, so native command output can never
corrupt the structured stream. An unsupported containerd preview emits a typed
schema-version-2 result before exiting nonzero.

```bash
osdk container prune --runtime docker --scope images \
  --context desktop-linux --execute \
  --accept-preview sha256:PREVIEW_ID

```

`--execute` alone is insufficient, as is a preview ID without `--execute`. An ID
from a preview whose owner, scope, target, endpoint/topology fingerprint, or
warning differs from the current preview is stale and is rejected, as is any
otherwise mismatched ID; rerun the preview and review its identity. Unchanged
bound fields produce the same deterministic ID. Global `--yes` answers only the
final execution prompt—it does not replace either execution gate. Docker uses
the captured endpoint value after confirmation, without looking up the context
name again. BuildKit execution is unsupported because the mutable builder name
is the only available execution handle and cannot be pinned atomically.

## Configuration and precedence

```toml
[container]
runtime = "auto"
builder = "auto"
platform = "runtime"
probe_timeout_ms = 1500

[container.registries."docker.io"]
mirrors = [
  "https://mirror-one.example/",
  "https://mirror-two.example/",
]
anonymous_only = true
resolve = "mirror"         # upstream (default)|mirror
```

`--runtime` and `--builder` override effective configuration for that command.
The non-secret selectors can also be set with `OSDK_CONTAINER_RUNTIME`,
`OSDK_CONTAINER_BUILDER`, and `OSDK_CONTAINER_PLATFORM`. Each captured probe
uses `probe_timeout_ms` plus fixed 64 KiB stdout and stderr ceilings.

Registry keys are canonical host names with an optional port, not URLs. Mirror
values must be HTTPS URLs without credentials, query strings, or fragments.
They are normalized with a trailing slash and deduplicated while preserving the
first configured order. Each registry accepts at most eight mirrors.
Project-level `[container]` configuration requires
explicit trust and replaces the lower-precedence section as a unit. Without an
explicit Docker Hub policy, osdk supplies `https://mirror.gcr.io/` and
`https://docker.m.daocloud.io/`. Any explicit Docker Hub block, including an
empty mirror list, completely replaces those built-ins.

`anonymous_only=true` is the policy default. Registry tests are always anonymous
regardless of that setting. A native Docker/containerd/BuildKit configuration
cannot guarantee that the runtime will never attach its own credentials, so a
plan with `anonymous_only=true` surfaces an `anonymous-only-not-enforced`
warning. `resolve=upstream` asks the origin to own tag resolution where the
runtime can express that separation; `resolve=mirror` allows the mirror to
resolve tags.

## Test an OCI registry and its mirrors

```text
osdk container registry test REGISTRY
  [--image IMAGE]
  [--platform OS/ARCH[/VARIANT]]
  [--json]
```

```bash
# Test the upstream API and the built-in Docker Hub candidates.
osdk container registry test docker.io

# Verify a tag or digest, select a platform from an image index, and test Range.
osdk container registry test docker.io \
  --image ubuntu:24.04 --platform linux/amd64

osdk container registry test ghcr.io \
  --image ghcr.io/example/tool@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef \
  --platform linux/arm64 --json
```

`REGISTRY` is a host with an optional port. It is always tested at its canonical
HTTPS upstream; `docker.io` uses `registry-1.docker.io` as the transport host.
Docker Hub adds the two built-ins when no explicit policy exists; other
registries without policy are upstream-only. Mirrors are probed in configured
order. An API-only
test calls `/v2/` on the upstream and every configured mirror. With `--image`,
the image registry must match `REGISTRY`; osdk resolves and verifies the upstream
manifest, then asks each mirror for that immutable digest rather than resolving
the moving tag again. It then samples the same layer from each mirror and ranks
only mirrors whose manifest is equivalent and whose Range response returned
valid bytes. API-only ranking measures reachability latency only; automatic
application always requires an image benchmark.

A digest selector is itself an immutable content identity. If the upstream API
is unavailable, osdk may therefore fetch that exact digest from each mirror,
verify its bytes, select the requested platform, and sample the layer without
allowing the mirror to resolve a tag. A tag selector never takes this fallback:
the upstream must first freeze it to a digest.

`--image` accepts tags and digests. A digest selector must match the returned
manifest bytes. For an image index, `--platform` selects exactly one child and
verifies its descriptor digest and size. Registry tests and mirror benchmarks
treat an omitted `arm64` variant as `v8` and an omitted `arm` variant as `v7`.
For example, `linux/arm64` and `linux/arm64/v8` can select the same child, while
`linux/arm/v6` requires a `v6` descriptor. The CLI value overrides an explicit
`container.platform`. For an upstream index, the JSON report sets
`manifest.status` to `platform-not-found` when no platform is supplied or when
zero or multiple descriptors match. When a mirror is checked directly for a
digest-pinned image, the same selection failure appears as `invalid-response`
in `mirrors[].status` for that mirror.

After validating an image manifest, osdk sends a bounded Range request for up to
16 KiB from its smallest layer and validates the exact
`Content-Range`; when the complete layer fits in the sample, it also verifies
the layer digest. The command never pulls or stores the complete image.

The diagnostic is anonymous: it does not read native credential stores, cookies,
client certificates, or ambient registry credentials, and it disables proxies.
A `401 Bearer` challenge may obtain an anonymous pull token only when its realm
is HTTPS and same-origin, except for the audited Docker Hub
`registry-1.docker.io -> auth.docker.io` and DaoCloud
`docker.m.daocloud.io -> m.daocloud.io` token paths. Any supplied scope must be exactly
`repository:<repository>:pull`. Tokens remain bound to the issuing origin, so an
upstream token is never sent to a mirror. Redirects are followed manually only
over HTTPS on the same origin and within the request/redirect budgets.

Each request timeout is `min(probe_timeout_ms, 60s)`. The total deadline is
`min(request timeout × 48, 5 minutes)`; with the default 1500 ms setting this is
1.5 seconds per request and 72 seconds overall. A run permits 48 requests by
default, with a hard ceiling of 64, and three redirects per request chain; it
bounds API/token/manifest bodies,
and reads at most the 16 KiB layer sample. `--offline` rejects this network
diagnostic before constructing its transport. `resolve` and `anonymous_only` do
not relax anonymity. The upstream remains authoritative for tags; an explicitly
supplied digest is the authority for the bounded fallback described above.

Human output is localized and conclusion-first. `--json` emits registry report
schema version 2 with typed API, manifest, blob-range, per-mirror microsecond
timing/rank, and the recommended order. Live timings vary, while field shape and
ranking rules remain stable. `recommended_mirror_order` contains zero-based
indices into the original mirror array, while each `recommended_rank` is a
one-based display rank.
It includes image names, platforms, digests, byte counts, registry origins, and
request count, but never tokens, raw response headers, or response bodies. For a
path-prefixed configured mirror, requests retain the prefix before `/v2/...`;
the diagnostic report deliberately shows only its origin.
With `--check`, the report is emitted first and the command exits nonzero unless
the aggregate Registry status is `healthy`.

## Plan native mirror configuration

```text
osdk container mirrors plan REGISTRY
  --runtime docker|containerd|buildkit
  [--builder NAME]
  [--native-config PATH]
  [--containerd-main-config PATH]
  [--json]
```

The positional registry must have a matching `[container.registries.<registry>]`
policy, except that Docker Hub can use the built-in policy. `--runtime` is
required—there is no `auto` mode—and one invocation plans
exactly that registry for exactly that native control plane. Other configured
registries are not folded into the plan. `--builder` is valid only with
`--runtime buildkit`; when omitted there, it uses effective
`container.builder`.

`--native-config` identifies the exact bounded input/target: Docker's daemon
JSON, containerd's `<config_path>/<registry>/hosts.toml`, or the selected
BuildKit builder's `buildkitd.toml`. If it is omitted, a plan that could otherwise
be locally actionable is downgraded to `manual-only` and has no generated
candidate. For containerd, `--containerd-main-config` is accepted only when the
discovered configuration has no active registry `config_path`; it identifies the
main containerd TOML that would need that path. Supplying it when `config_path`
already exists is an error.

```bash
osdk container mirrors plan ghcr.io --runtime containerd \
  --native-config /etc/containerd/certs.d/ghcr.io/hosts.toml --json

osdk container mirrors plan docker.io --runtime buildkit \
  --builder team-builder --native-config ./buildkitd.toml --json
```

Runtime behavior is intentionally not flattened:

| Runtime | Plan boundary | Path-prefixed mirror |
| --- | --- | --- |
| Docker | Only `docker.io` is supported. A local/rootless target with `resolve=mirror` and an explicit daemon JSON can be `ready`; `resolve=upstream` is `manual-only` because Moby cannot separate origin resolution from mirror transfer. Applying the described change would require a daemon restart. | Rejected because Moby `registry-mirrors` accepts origin URLs only. |
| containerd | Plans the exact registry namespace in `hosts.toml`. `resolve=upstream` grants mirrors `pull`; `resolve=mirror` grants `pull, resolve`; `push` is never added. Existing unrelated host/TLS entries are preserved in the in-memory candidate. | Preserved as the full host-table URL. It remains a base prefix before containerd appends `/v2/...`; osdk therefore does not infer `override_path`. |
| BuildKit | The Docker driver is `unsupported` because it uses Engine policy. A local `docker-container` builder can be `ready` with `resolve=mirror` and an explicit TOML; it reports `recreate-builder`. Kubernetes, remote, cloud, and upstream-resolution cases are `manual-only`. | Rendered in the non-serialized candidate TOML without the `https://` scheme as `host[:port]/path`, preserving the path. |

The human report starts with the deterministic `sha256:` `plan_id`, then
applicability, change/candidate counts, activation requirement, and warnings.
`--json` emits mirror-plan schema version 1. The ID binds the canonical target,
policy, input and candidate fingerprints, semantic changes, privilege, activation,
validation steps, and warnings; changing those semantics changes the ID.

Plan JSON is operational metadata, not an anonymized report. It serializes
canonical absolute native-config paths, the selected Buildx builder name, and
containerd namespace/config path. For mirrors it exposes only a redacted origin
and `has_path_prefix`; the exact prefix is replaced by a redaction marker. Review
the output before sharing. The exact prefix itself is never serialized: the
policy fingerprint always binds it, and when a candidate exists its hidden bytes
and candidate fingerprint bind it as well. JSON stores input state, sizes, and
SHA-256 fingerprints and candidate size/format/fingerprint, but not existing
native config contents or generated candidate bytes.

`mirrors plan` performs only bounded, no-follow reads and native discovery. It
does not write a file, elevate privileges, restart a daemon, or recreate a builder.

## Benchmark and apply mirrors

```text
osdk container mirrors apply REGISTRY --runtime docker|containerd|buildkit
  --native-config PATH [--builder NAME]
  [--containerd-main-config PATH]
  [--image IMAGE] [--platform OS/ARCH[/VARIANT]]
  [--dry-run] [--accept-plan SHA256] [--json]
```

Docker Hub defaults to `library/alpine:latest` for manifest equivalence and
bounded Range benchmarking. Platform selection prefers explicit `--platform`,
then effective configuration, and defaults to `linux/amd64` only when neither is
set. Other registries require `--image`.
An explicit policy restricts candidates to exactly that list and preserves its
`resolve` trust semantics. Benchmarking filters failures and reorders passing
mirrors; it never silently upgrades `resolve=upstream` to `resolve=mirror`.
Interactive use
prints the benchmark and fresh plan, asks once, and applies without requiring
the user to copy a plan ID.

Unattended use is a two-step handshake: obtain the current `plan_id` with
`--dry-run --json`, then rerun with global `--yes --accept-plan <plan_id>`. Any
change in runtime identity, policy, input, or candidate produces a different ID
and is rejected. Apply accepts only a `ready` plan with exactly one candidate,
takes an osdk apply lock, recaptures the input with no-follow checks, validates
the candidate JSON/TOML, and, for Docker, runs `dockerd --validate` against the
generated daemon JSON. It then creates a restricted sibling backup for an
existing file, flushes and syncs a sibling temporary file, and atomically
replaces the target while preserving existing permissions. Successful output
includes the backup path. The native validation also runs during `mirrors apply
--dry-run`; a missing or rejecting `dockerd` fails before any native
configuration is written.

Apply never invokes sudo, configures remote contexts or Docker Desktop, or
automatically performs `restart-daemon`/`recreate-builder`; success output names
the remaining activation. `--dry-run` neither prompts nor writes.
If no mirror passes, human output includes the diagnostic before the error;
`--json` writes a schema-version-1 `no-verified-mirror` envelope containing the
complete registry diagnostic, then exits nonzero.

## Status guidance

| Status | Meaning | Typical next step |
| --- | --- | --- |
| `healthy` | Client and selected daemon/builder responded | No action |
| `degraded` | Only part of the expected typed data was available | Inspect the native service and retry |
| `client-only` | The CLI exists but no daemon/builder was confirmed | Start or select the intended service |
| `permission-denied` | The endpoint exists but the current user cannot inspect it | Prefer rootless Docker on Linux; use the `docker` group on a trusted rootful host only after accepting its root-equivalent risk |
| `unreachable` | The selected endpoint did not respond before the bound | Check the daemon, context, socket, or network |
| `unsupported-version` | The native CLI is older than the machine-readable contract osdk requires | Upgrade the native tool |
| `not-installed` | The required executable could not be started | Install it or choose another runtime |

Cache status uses a more specific status set:

| Cache status | Meaning |
| --- | --- |
| `available` | Aggregate records and byte totals were parsed successfully |
| `not-installed` | The required Docker or Buildx executable is missing |
| `permission-denied` | The native cache interface rejected the current user |
| `unreachable` | The native service reported a connectivity failure |
| `timed-out` | The bounded cache query exceeded `probe_timeout_ms` |
| `unsupported` | No safe aggregate interface exists; currently returned for containerd |
| `unsupported-version` | The native CLI is too old for the required machine format |
| `output-truncated` | A fixed capture ceiling was reached |
| `invalid-output` | Successful output did not satisfy the typed aggregate schema |
| `command-failed` | The native command failed without a more specific classification |

Doctor, cache status, registry test, mirror planning, mirror-apply dry-run, and
prune preview are read-only. `container pull`, an approved `container prune`, and
an approved `mirrors apply` are direct native mutation paths. Mirror apply writes
only the named config file, and none of them elevates privileges, starts or
recreates builders, restarts daemons, or inspects private runtime store
directories. Registry tests perform only the bounded metadata and Range
reads described above. See the [native container diagnostics and operations
implementation](../../internals/containers) for the selection, launch, plan,
preview, and disclosure boundaries.
