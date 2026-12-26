# npm Developer Tool Implementation

This page describes the internal boundaries of the dynamic `npm:<package>`
backend. See [npm Developer Tools](../guide/tools/npm) for user commands and
configuration examples. This backend is related to, but distinct from, the
standalone `npm` CLI backend and the registry preflight for project dependency
commands.

## Identity, resolution, and lifecycle orchestration

[`ToolRequest::parse`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/version/mod.rs)
recognizes `npm:` first. For an unscoped package, the `@` after its name
separates the version. For a scoped package it first parses `@scope/name`, then
uses the second `@` as the version separator. Request parsing and inventory
identity both normalize package names to lowercase. Empty
names, scope-only names, extra path segments, backslashes, colons, and whitespace
are rejected. Bare `npm` continues to map to the built-in npm CLI backend and
cannot be shadowed by the dynamic backend.

[`Registry::get`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/registry.rs)
constructs `NpmPackageBackend` on demand. The common lifecycle needs no special
Clap subcommand: `use`, `install`, `exec`, `outdated`, and `upgrade` pass the
same `ToolRequest` to the backend, while `list`, `current`, `where`, `uninstall`,
and `reshim` recover dynamic backends from configuration and disk inventory.

When a request set contains an npm tool but no Node,
[`inject_node_dependency`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs)
adds the Node selected for the current directory, or `latest` when none is
declared. Installation orchestration completes Node serially before scheduling
the remaining tools concurrently. The managed npm subprocess runs against only
that managed Node; neither installation nor shim execution treats a system Node
on PATH as an implicit dependency.

`use` adds two scope-specific branches before that legacy flow. A non-global
`npm:*` request inspects the nearest `package.json` and, when present, mutates
that real project. A global request ignores project state and installs under an
osdk-owned prefix. If local discovery finds no `package.json`, execution falls
back to the original isolated backend path.

Before resolving or installing an osdk-owned dynamic npm tool,
[`identity_options`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/dynamic.rs)
accepts only `installer` and `allow_builds` as public identity inputs. Internal
`__osdk_*` fields injected while replaying a lock are deliberately excluded. The
installer value is canonicalized, while `allow_builds` normalizes false-like
values by omitting the default deny policy, true-like values to `true`, and a
package list to a lowercase, sorted, deduplicated comma-separated value. An
`installer=auto` default is omitted as well. Unknown public keys fail before
installation. Those normalized material options feed the complete canonical
install identity together with tool, exact version, platform, scope, dependencies,
and materials; its domain-separated BLAKE3 `install_id` uses the `b3-v2:` format.

## Installer planning and one-shot delegation

[`npm_tools.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/npm_tools.rs)
plans the complete installer before mutation. `auto` resolves three signals in a
fixed order: a declared `packageManager`, then the installer that owns the
incumbent native lock, then the configured default. Current supported inputs are
pnpm v9 and npm lock v2/v3. A `packageManager` declaration is checked against the
lock owner; conflicting or multiple locks fail closed. Explicit
`installer=npm|pnpm` bypasses the declaration but not lock compatibility.

The last-resort default comes from `settings.npm.default-installer`
(`OSDK_NPM_DEFAULT_INSTALLER`) and is modelled as its own enum rather than
reusing the planner's installer type, so `auto` can never be configured as its
own fallback and adding a future backend touches one declaration. Because the
default is consulted only after both project signals, changing it never migrates
a project that declares an installer or already owns a lockfile.

Initial discovery chooses a candidate installer without mutation. After taking
the per-project npm lock, osdk reopens the manifest and native lock and replans
from the original requested installer (`auto` or an explicit choice), so a
concurrent lock-owner change cannot leave a stale concrete plan. The concrete
plan selected under that lock is then fixed for invocation. Native project
delegation uses an exact managed npm or pnpm executable, a managed Node, a
preflighted registry environment, and one subprocess invocation. Any non-zero
exit is returned as-is; there is no fallback replay through another native
manager. Project dependency-section selection is also fixed before invocation:
existing production, optional, peer, or development placement is preserved and
a missing package defaults to development dependencies. All project-add paths
disable lifecycle scripts.

## Real-project publication and activation

After a project installer succeeds, osdk verifies the installed package's name
and exact version, parses its declared bin entries, confines each canonical
target to the package directory, and checks the package-manager launcher. It
does not put the raw `node_modules/.bin` on PATH. Instead, it builds an immutable
curated generation containing only the declared bins of npm packages selected
in project configuration:

```text
<project>/.osdk/npm-bin/
  current
  publish.lock
  generations/<sha256>/
    manifest.json
    bin/<activated curated launchers>

<project>/node_modules/<configured-package>/<declared target>
<project>/node_modules/.bin/<source launcher, validation only; never activated>
```

The generation ID is SHA-256 over its schema, platform, sorted selections, and
sorted bin records. On Unix the curated entries are relative symlinks to the
canonical declared package targets; on Windows they are constrained `.cmd`
wrappers invoking managed Node. Duplicate command names across selected
packages fail closed (case-insensitively on Windows). Generation construction
uses a staging-directory rename, and the JSON `current` pointer is written
through an atomically replaced temporary file. Existing selections are carried
forward only while their configured specs still match. A later transaction
failure restores the previous pointer; completed unreferenced generations may
remain and there is currently no stale-generation garbage collection.

After publication, osdk atomically updates `osdk.toml` with exact Node plus the
structured npm selection, writes compact native-lock metadata to project
`osdk.lock`, and trusts the exact generated config. It does not create an
osdk-private npm tool install for this branch. `.osdk/npm-bin/` is derived local
state and should normally be ignored with `/.osdk/npm-bin/` at the package root
or `**/.osdk/npm-bin/` for nested workspace packages, rather than ignoring every
possible future `.osdk` file.

At each shell activation, osdk first requires an npm selection from a trusted
project config at the same canonical root as the nearest regular
`package.json`. It then revalidates the `current` pointer, schema/platform and
content-derived generation identity, owned non-symlink directories, exact file
set, configured specs, installed package identities and versions, declared
targets, and every curated launcher. Missing or invalid state is silently
omitted from the activation delta. A valid curated bin directory is prepended
ahead of osdk shims and managed runtimes, unless it contains a `node` command,
in which case the entire generation is omitted.

## Isolated and global npm execution

Isolated `install` and `exec` use
[`npm_package.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/npm_package.rs)
and
[`native_npm.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/native_npm.rs),
which runs the managed Node's own `npm-cli.js` as a subprocess. That path creates
one osdk-owned synthetic project per package/version; osdk owns Node, version
selection, and lifecycle orchestration.

Running npm as a subprocess rather than linking a resolver in-process is a
deliberate boundary. `osdk` is a multi-threaded Tokio runtime, and a library that
mutates the process working directory or environment would corrupt unrelated
worker threads. A child process cannot; it also keeps a hung or crashed installer
from taking the CLI down with it.

The child's environment is cleared and rebuilt from a minimal allowlist rather
than inherited. `NPM_CONFIG_CACHE` points at the osdk-owned cache, and both
`NPM_CONFIG_USERCONFIG` and `NPM_CONFIG_GLOBALCONFIG` point at an osdk-owned
empty `.npmrc`, so an ambient user or global `npmrc` cannot redirect the registry
or re-enable lifecycle scripts. On Windows osdk invokes `node` with the resolved
`npm-cli.js` path instead of `npm.cmd`, avoiding the shell wrapper entirely.
Proxy variables are forwarded deliberately; a 30-minute timeout and 4 MiB
stdout/stderr capture limits bound a runaway install.

Global `use` runs the selected manager's real global-add inside an
osdk-controlled prefix. npm writes the standard prefix layout, which osdk then
adapts:

```text
<global-install>/lib/node_modules/<package>/    # Unix
<global-install>/node_modules/<package>/        # Windows

<cache>/npm/v1/cache/
<store>/npm/
```

osdk locates the selected root package in that tree, clears the native bin
directory, and reconstructs relocatable launchers solely from the selected
package's declared `bin` entries. It then validates package identity, exact
version, target containment, every launcher, inventory, and completed state
before promoting the staged root and publishing shims.

The npm cache and store are shared across isolated, project, and global
operations, while each project or controlled global install retains its own
native lock. `npm install --global` does not write a lockfile, so no native-lock
identity is recorded for that scope. npm and pnpm global delegates pass through
their native offline flags when installation is required.

## Automatic source selection and cache identity

The dynamic npm backend reuses the npm CLI backend's artifact sources, which are
npmmirror and the official npmjs registry by default. They pass through the
common [`ranked_source_list`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs):

1. an explicit pin is the sole candidate for a synthetic project install;
2. `ordered` follows priority;
3. the default `auto` mode probes concurrently and ranks throughput first, with
   time to first byte as the secondary factor;
4. results are reused for `cache_ttl`, while `--refresh-sources` forces a probe.

Unlocked installation rebuilds the synthetic project before each source.
Graph-only resolution for `osdk lock` now does the same: it removes the previous
`package-lock.json` before every attempt and always passes
`--package-lock-only --ignore-scripts`. A failed attempt therefore cannot look
successful or execute package lifecycle scripts. Frozen replay of an existing
lock remains single-shot.

The source-probe cache uses schema 2 and stores a BLAKE3 fingerprint of the
candidate set. The fingerprint covers order, ID, kind, index/download URLs,
priority, enabled state, credential forwarding, and header names; header values
are represented only by hashes. A changed candidate set therefore cannot reuse
an incompatible ranking, and credentials are not persisted in clear text.
Offline mode can reuse a compatible cached order; with none, it keeps static
source order and performs no probe.

osdk's own npm metadata requests and source probes honor explicit
`Source.headers`, but only for the configured index/download origin. Headers
survive same-origin redirects and are permanently removed after the first
cross-origin redirect. The managed npm/pnpm delegates receive only a registry
override inside an otherwise empty osdk-owned configuration, so package fetches
do not forward `Source.headers`. Global managed-tool installation uses `plan_isolated` to separate authentication from
routing: credentials in layers isolated by `env_clear` and empty user/global npmrc
files do not block anonymous installation and are never copied. Native registries retain
their URL: a known public one and a private/unknown one alike become the only candidate
(`Selected`, no probe, no mirror swap, no credentials); when the installer is refused with
401/403 by a private registry, the error points at `[registries.npm] default`. Scope routing,
credentials in the URL, custom TLS/proxy policy, unreadable configuration and
authentication in managed Node npmrc files still fail closed.
The normal `plan` retains native pass-through behavior.
Registry preflight in `package_registry.rs`
applies to npm/pnpm/Yarn/Bun/Deno commands that users run later, evaluates each
invocation independently, and must not be described as using this TTL cache.

Synthetic projects parse only the native default registry. Scope-only, proxy and
TLS settings retain the original tool `[sources]`; a real default must be anonymously
usable. Offline skips native preflight; `precedence.npm=osdk` uses `[registries.npm] default`.
The shared process adapter marks injected registry values. Synthetic installs ignore
matching osdk values and npm lifecycle registry exports (both
`npm_config_registry` and `NPM_CONFIG_REGISTRY` on Windows), then reread user configuration. Metadata, integrity, lock graphs and the installer use one source.
Global config discovery is shared with normal npm preflight: explicit `GLOBALCONFIG`
wins; otherwise `NPM_CONFIG_PREFIX`, `npm_config_prefix` or `PREFIX` selects
`etc/npmrc`. Synthetic preflight extracts only its default registry.

## Build-script policy and structured configuration

For isolated and global installs, the default `BuildPolicy::Deny` disables root
and transitive lifecycle/build scripts by passing `--ignore-scripts` to the
managed npm subprocess.
`allow_builds` comes from a CLI string or structured `[tools]` entry:

- false values and an empty value remain deny;
- a package array is recorded in the installation identity, but the current
  osdk npm install adapter does not support a package-name list; npm 12's native
  command supports per-package `--allow-scripts`, which the managed install does
  not use yet. Under npm the allowlist therefore fails before the install rather
  than silently allowing the whole graph. Select pnpm when a genuine per-package
  allowlist is required;
- a true value explicitly allows scripts throughout the dependency graph. From
  npm 12 on, install scripts are blocked by default, so dropping
  `--ignore-scripts` is not enough: osdk also passes `--ignore-scripts=false` and
  `--dangerously-allow-all-scripts`. Before npm 12 scripts already run by
  default, so osdk only drops `--ignore-scripts` and does not send a flag that
  older npm does not know. If the managed npm's major version cannot be read,
  `true` fails before the install instead of promising an opt-in it cannot
  deliver.

Because the allowlist is still part of the material option identity, changing it
re-fingerprints the install; a later pnpm reinstall therefore keeps the recorded
intent accurate.

Native pnpm 11 global script diagnosis reads
`<PNPM_HOME>/global/v11/pnpm-workspace.yaml`, or `v11/pnpm-workspace.yaml` under
the root selected by `--global-dir`. The shared core parser evaluates boolean
`allowBuilds` rules with matching denials before permissions; CLI `--allow-build`
overrides the same key. CLI also overrides the global workspace values of
`ignoreScripts` and `dangerouslyAllowAllBuilds`. The calling project and XDG
`config.yaml` do not supply global `allowBuilds`. Unresolved rules and unreadable
files yield an unknown policy with locations, without inferring past execution.
For a local archive, the group lockfile’s root dependency, package version and
tarball path identify its exact `name@file:path` build rule. A name-only rule
can deny a local build but cannot allow one.
Package lookup deduplicates by installation key and physical directory, so a
group directory and its hash link produce one observation. Different versions
and installation aliases remain separate.
pnpm 9/10 retain their separate version branches.

Regardless of the eventual install policy, `osdk lock` uses
`ignore_scripts = true`, `run_root_lifecycle = false`, and
`lockfile_only = true` during graph generation. Structured tool entries support
strings, booleans, and string arrays. During layered configuration, a complete
higher-precedence tool entry replaces the lower entry with the same name; its
fields are not merged. `use -o allow_builds=esbuild,sharp` normalizes and
persists a string array, while true/false becomes a boolean, keeping generated
project configuration structured.

## Lock schema 4, compatible npm metadata, and native graph ownership

The current write format for `osdk.lock` is lock schema 4, retaining schema 3's
npm metadata model. Each npm tool records its
request, exact version, options, and `npm` metadata. It does not write a
generic `artifact` table, and it no longer stores any graph payload or graph
path in the main lock:

```toml
[platforms.linux-x64.tools."npm:prettier".npm]
package = "prettier"
installer = "npm"
scope = "project"
node_version = "24.1.0"      # optional

[platforms.linux-x64.tools."npm:prettier".npm.native_lock]
kind = "npm"
format = "package-lock-v3"
sha256 = "<64 lowercase hex characters>"
```

Public `installer` and `allow_builds` options remain in the lock's `options`
table and are replayed into the request; internal `__osdk_*` metadata is never
serialized there. This is separate from `.osdk-install.json` schema 1 below. The
older “schema 2 sidecar” terminology in this section means lock schema 2's npm
graph sidecar, not a dynamic install-identity format.

On write, the CLI extracts npm metadata from the installed tool or declared
private options: package name, installer, scope, an optional exact Node
version, and optional native-lock owner/format/SHA-256. Project-aware `use`
hashes the native lock beside the real `package.json`. The native lock remains
owned by the chosen package-manager operation. Global pnpm installs retain their
native lock under the controlled install root and record its identity in the user
lock; npm's real global mode creates no dependency lock, so that identity is
absent. The native
payload itself is never persisted in
`osdk.lock`. The main lock is currently limited to 16 MiB, and schema 4 writes
only atomically replace the main lock.

This is an intentional limitation: the compatible npm metadata does not capture the
transitive dependency graph and cannot reconstruct it by itself. The real
project's native lock, or the pnpm native lock in a controlled global install
directory, remains the graph source of truth. npm global installs have
no equivalent graph lock.

Argument-free `osdk install` reading a schema 3 or 4 lock reinjects that metadata as
private options and validates package/backend identity, installer/scope
consistency, any exact same-platform Node version, and any recorded native-lock
format/SHA-256 against the owning installer's constraints. The main lock no
longer provides a graph/path field, so this path restores metadata rather than
a sidecar path.

A schema 1 lock without npm entries remains readable and upgrades on its next
successful write. A schema 1 lock containing any `npm:*` entry, including the
old inline graph representation, cannot be consumed, merged, or saved and must
be regenerated instead of being falsely migrated to the current metadata-only
format.

Legacy lock-schema-2 sidecars remain frozen-read compatible. When an older sidecar entry is
read, osdk still validates the package, Node version, `package-lock-v3`, 64-character
lowercase SHA-256, canonical sidecar path, and non-symlink sidecar directory and
file, then rereads the full UTF-8 payload with the 16 MiB bound and recomputes
its digest. Only after that validation does the graph become a compatibility
input to the backend. A later successful write migrates the entry to lock schema 4
metadata only; the existing sidecar file is not deleted automatically.

The installed manifest retains only the frozen graph digest. During local
inventory checks, osdk reads the installed `package-lock.json` and compares
its SHA-256 with both the receipt and the digest in the install identity.
Editing the receipt to agree with a modified lock still fails that check.
Replaying the original project lock still requires the full sidecar above.

## Isolated/global install identity, shims, and conflict rejection

For an isolated install, the backend scans the synthetic project's complete
`node_modules/.bin`, so recorded bins may come from the root package or
transitive dependencies. For a global install, normalization instead resets the
manager-produced bin directory and recreates launchers only for the selected
root package's declared bins. Both paths write `.osdk-install.json` schema 1. Its
nested `identity` contains `tool`, exact `version`, `platform`, `scope`, canonical
`material_options`, `dependencies`, `materials`, and `install_id`. `install_id` is
the domain-separated canonical `b3-v2:` identity and is also used in the physical
root. Relative executable paths are validated against that root; backend-specific
observations such as graph integrity and native-lock hashes live in a separate
receipt and never become alias ownership. A bin name must be a single filename and its resolved canonical target
must remain inside the root; missing bins, duplicate names, traversal, or a
tampered identity are rejected. Scans do not follow symlinks and bound traversal
depth, manifest count, and file size.

Dynamic roots are fingerprinted beneath the backend and exact version, with
isolated and global npm remaining separate namespaces. Consequently, multiple
same-backend/version identities can coexist in one scope.

Plain npm uninstall filters the isolated inventory by the requested version.
It excludes user-level declarations before looking up a named project alias,
a direct project key or other project aliases, in that order. Package keys
compare by canonical lowercase name. Explicit options are applied before
comparing identities at the same priority. Invalid selected aliases and
conflicting identities stop removal.

Without a project declaration or explicit options, it validates each candidate using the identity in
its manifest, including the Node dependency and registry. Multiple matching
identities for the chosen version block removal. Global options do not
resolve that ambiguity. The diagnostic about an unchanged global installation
requires a verified global copy and no verified isolated copy. Damaged
isolated copies may still be on disk.

In the current schema-4 lock bridge, the exact managed Node dependency is part
of the install ID. A legacy frozen-graph digest participates when it is already
an input before installation. Compact native-lock hashes are currently injected
both during replay and after a fresh install, so they remain validated receipt
evidence rather than a path selector. Unlocked observed graph/SRI data follows
the same rule.

`.osdk-tool.json` is legacy detection metadata only. Neither its old schema 1 nor
schema 2 authorizes reuse, activation, shim execution, `where`, uninstall, or
`reshim`; there is no compatibility contract between those dynamic-inventory
schemas. A legacy install must be reinstalled to publish `.osdk-install.json`
schema 1.

The CLI and shim derive a `bin name -> backend owner` map from exact install
identity records. For an active dynamic request, reuse, activation, shim dispatch,
`where`, uninstall, and `reshim` select the fingerprinted root whose complete
`b3-v2:` identity matches the request. A missing, legacy, or mismatched identity
fails closed rather than exposing its bin paths or selecting a sibling root.
Bin-owner resolution is a separate check:

- one owner routes directly;
- at runtime, multiple owners with exactly one selected in current configuration
  route to that owner;
- runtime dispatch refuses when multiple candidates remain; CLI shim generation
  and rebuild always fail closed across multiple installed backend owners,
  removing the ambiguous managed shim and returning an error;
- multiple versions of one backend are not an owner conflict and use normal
  current-directory version selection;
- coordinated `npm`/`npx` routing between Node and the standalone npm backend is
  the sole exception.

The fail-closed boundary is therefore **shim publication and command routing**.
Package contents may already have been materialized; the conflict must not be
described as a globally rolled-back installation transaction.

## Global install-script diagnosis

`GlobalDiagnosticContext::from_owner` initializes effective global mode for both managed and System entries, in CLI, environment, user, global and builtin order, preserving explicit `--no-global`. Source capture and post-install diagnosis share this rule. `native` additionally resolves native directories; managed entries retain their shared prefix.

Package inventory is shared through `backend::npm_package`'s `InstalledNpmPackage`
and `scan_node_modules`. Each record carries the install key, manifest name and
version, link/alias markers, install-script declarations, and validated bin
metadata. npm migration reads its prefix's `node_modules` directly; pnpm's bounded
layout walk only locates `node_modules` directories before using the same reader.
`manifest_bin_entries` accepts packages without bins; the controlled-install
`package_bin_entries` wrapper requires at least one command. Migration promotes
any package parse error to a whole-operation error, while diagnosis records it in
`unknowns` and continues with other packages. Exact-version validation and the
native-package migration guard remain in the migration entry point.

The `global_scripts` module in `osdk-core` is the single read-only inspection.
The shim calls it after a global install, update, or remove exits, and
`osdk doctor` reuses the same entry point for existing packages. It adds no
`Backend` trait method and no install-only dependency. The inspection code does
reach the shim: on a Linux release build the shim grew from 5,145,080 to
5,218,328 bytes (+1.4%) and the CLI from 17,842,216 to 17,907,304 bytes (+0.4%),
well below the 10% size budget.

Inputs are the actual manager identity (its version is read from the executable's
own `package.json`; Unix symlinks are resolved, and both
`<node>/lib/node_modules/npm` and the Windows `<node>/node_modules/npm` layout
are accepted), the invocation classification, the complete child environment,
and the global layout. Per package the output separates three facts: declared
script kinds (including implicit node-gyp from `binding.gyp`), the current
policy, and bin-target observations (missing, `ExeShellText`, unreadable).
Execution history is always unknown; a declared script or a present target does
not by itself prove the install succeeded.

Manager package roots use `dunce::canonicalize` to simplify Windows verbatim
paths. Config-source descriptions omit the `\\?\` prefix and retain the
`\\server\share` spelling for UNC paths; file access keeps native path semantics.

npm 12 resolves policy from CLI/environment, user, global, and builtin layers and
skips the project layer for global installs; `ignore-scripts` wins over the
allowlist. Allow entries may be a package name, `name@*`, an exact version, or
several exact versions joined by `||`; ranges and dist-tags are ignored. Lists
split on commas only, matching npm's parser. Entries are matched against the
resolved source from an npm lock, a verified osdk source record, or a link (a registry tarball URL, a
`file:`/`directory:` path, or a link target), not the package's self-reported
manifest name: a local tarball or directory is allowed by its recorded path, an
alias by the real package name, and a missing resolved source downgrades the
conclusion to unknown instead of trusting the self-reported name. Repair hints
use that same recorded source: a file path for a local package and the real
name for an alias. Registry reinstall targets use the version in the resolved
URL. Unknown sources retain inspection locations and ask the user to verify the
permission identity before adding the flag to the original command; no registry
target is inferred. pnpm 9 runs
builds by default; 10/11 reject unapproved builds and read `allow-build` and
`only-built-dependencies`. An unreadable config file downgrades the conclusion
to unknown and lists its path. Builtin configuration supplies the initial file
paths, then CLI/environment and user configuration take precedence when
selecting `userconfig`, `globalconfig`, and `prefix`. Global installs skip project
configuration. `${VAR}` expands from the complete child environment, with
`${VAR?}` defaulting to empty and backslash escaping preserved. An unresolved
required variable keeps the conclusion unknown and identifies its config file.

Native npm global installs do not save a hidden lock. Before installation, the shim reads an explicitly requested local tarball. Afterwards it reads only the relevant npm cache packument and archive, verifies cache checksums and registry integrity, and compares the archive manifest with the installed manifest. The actual prefix contains `.osdk-script-sources.json`, holding resolved sources, manager identities and file bindings; argv, environments, script bodies and credentials are not retained. `doctor` reuses verified sources only while their bindings match the current installed files; changed files require verification again.

A global mutation invalidates the affected install keys before execution and retains their previous verified sources and file bindings in memory. Completion prefers newly verified sources. If the command fails or no new source can be verified, the old record is restored only when the current file binding exactly matches the previous binding. No-op updates/rebuilds and failed reinstalls therefore preserve the original diagnosis; changed installations keep an unknown source. A nonzero exit establishes no new source. Records bind the prefix, manager path/version, install key, complete manifest, and directory/bin file identities, timestamps and observation digests. Short locks protect only state reads and writes, never the npm subprocess; overlapping commands may update a record only while they own its current transaction.

Capture supports explicit local tarballs, exact registry/alias requests and named remote tarballs. Directory links continue to use their actual link targets. Missing verifiable metadata, archives or request identities produce an unknown result and a hint to inspect the original command. No npm lock is synthesized and no package code is executed.


`GlobalRequestedPolicy` is the single controlled-build policy model. Option
parsing, native install arguments and post-install diagnosis use the same type.
`receipt_identity` writes `deny`, `allow-all` or `packages:...`; doctor reads it
with `from_receipt`, preserving unrecognized old or future receipt values as Unknown.

An osdk-owned global install takes its policy from validated options during
installation and from the receipt's `build_policy` during later inspection,
rather than re-deriving it from a user npmrc, because its isolated environment
ran with empty user/global npmrc files and explicit flags. Its remedy is
therefore `osdk use -g ... -o allow_builds=...`, not a native `npm config set`.
Links, aliases, and local tarballs are never turned into invented registry
reinstall specs.

Controlled `use/upgrade -g npm:` captures the manager identity, argv, complete
isolated environment, and npm/pnpm layout at the actual `run_native_installer`
boundary, then reuses `inspect_osdk_global_packages`. Policy comes from the
validated install options, so failures can be inspected before a receipt exists.
Manager or later artifact-validation failures emit advisories before
`StagedInstall` cleanup, without recording a temporary installation identity.
Successful installs wait for publication, switch the diagnostic layout to the
final root while retaining the real execution parameters, and record the final
installation observation. Artifact paths in successful advisories therefore refer to the published installation root. Reusing an existing install adds no scan. Diagnostics
do not decide the install result, publication rollback, or cleanup.

System and managed shims share global-mutation classification, scan scope, inspection
and deduplication, while each entrypoint retains its own unknown-item hints. The
managed shim constructs its context once before starting the child; source capture
and post-exit diagnosis use that same manager, invocation and environment.

`run_and_sync_global` keeps the child's real exit code and triggers the check
only for global, non-dry-run install/update/remove invocations. Explicit install/update
targets narrow the scan; calls without named targets inspect the full layout. Remove
always reads the full layout before clearing disappeared keys under that root,
preserving the records of other packages whose observations are unchanged. Deduplication
state lives in `<data>/global/.script-diagnostics.toml`, keyed by manager,
global root, and install identity, and stores only an observation fingerprint
(no argv, environment, token, or config text). An unchanged observation is not
repeated, a policy or artifact change is reported again, and removed packages
drop their keys; non-installing commands such as `npm --version` do no package
scan. All diagnosis lines go to stderr and every failure is advisory.
States and reasons are translated at the display boundary, including an
unrecognized receipt `build_policy`. Raw policy values, package names, and paths
remain unchanged; switching language does not change the stored observation fingerprint.

`doctor` rebuilds the context from the current executable and environment and
uses the same package-manager route as the shim: an explicitly selected
standalone npm/pnpm or a `System` execution source wins, otherwise the selected
Node's bundled npm is inspected; an installed but unselected manager is reported
only as a labeled candidate, never as the current one. osdk-owned tools come
from the install inventory and their receipts; a missing receipt or unreadable
manifest marks only that package unknown. One failing manager or package does not suppress the rest of doctor's
output.

## Main verification points

Unit and contract tests cover namespaced/scoped parsing, option normalization,
canonical `b3-v2:` install identity, schema-1 identity validation, installer planning,
dependency-section retention, one-shot native delegation, compact lock metadata,
global-prefix arguments, native-lock identity, curated generation publication
and revalidation, raw-project-bin exclusion, inventory scanning, and shim
conflict behavior. Compatibility tests retain legacy lock-schema-2 sidecar
validation, legacy `.osdk-tool.json` detection without execution, and
lock-schema-1 npm-migration rejection boundaries. Cross-platform changes remain
subject to the repository's Linux workspace tests and full Windows GNU Wine
suite.

## Native global-command routing

Direct native global installs are separate from dynamic npm receipts. The shim scans known shared bin directories; npm/pnpm/Yarn applications use the shared Managed/System Node resolver, without resolving or requiring the package-manager installation. Missing selection or a broken selected host fails before executing the launcher; installed-version inventory is never a default. System hosts restore injected locator variables using a complete child environment. With a managed Node host, `execution::node_child_path` orders the child PATH: explicit tool directories listed after the first Node directory and the shared npm bin move ahead of the full Node directory, so ordinary commands there win over legacy globals. When one of those directories carries a runtime name, osdk adds an earlier cached directory containing the selected Node's launchers only for the colliding names (`node`, `npm`, `npx` or `corepack`). The original directories and shared launchers remain available to the child. Node shims, dynamic npm tools, npm/pnpm/Yarn shims (including system package managers paired with managed Node) and `osdk exec --tool` share this rule; external Node directories keep their order. Recognized native executable headers skip runtime selection, and direct env shebangs can select Bun/Deno. Native wrappers and absolute interpreters are preserved, not parsed into a replacement install plan.

Yarn Classic discovery scans `node_modules/.bin`. Go/Cargo output directories also participate in global discovery; their application shims do not resolve compiler versions. Rust SDK binaries and reserved/identity-verified rustup proxies stay in toolchain ownership. `reshim` discovers these native applications without creating managed receipts or portable locks. Native package removal remains the native manager's responsibility.

Exec resolves a known native global entry directly when its execution plan supplies the required host; this prevents shim re-entry from replacing an explicit CLI version with the project selection. Native global entries remain outside receipt and lock authority.

Global command reconciliation compares the enumerated command names as well
as the aggregate directory timestamp. Matching timestamps alone cannot prove
that a rapid uninstall/reinstall or another bin directory was unchanged.

## Native defaults for managed npm

The bundled npm root (`lib/node_modules/npm` on Unix, `node_modules/npm` on
Windows) and each independent npm root record `Dirs::npm_global_prefix()` in
their `npmrc`. Using the builtin configuration layer also replaces the Windows
bundled AppData default before it changes globalconfig lookup. Only prefix
defaults are replaced; other keys and user configuration are preserved. Atomic
replacement detaches CAS hard links; unchanged content is not rewritten. Install,
reuse and `reshim` refresh defaults, with no writes in shim startup or prompt hot
paths. Run `reshim` after relocating data. Environment injection still overrides
builtin defaults; original npm retains native user, environment and CLI priority.

## Legacy Node-global migration

`doctor` reads only top-level package metadata, including scoped packages, in
each Node install’s `node_modules` (`lib/node_modules` on Unix), without running
npm. `node migrate-packages --to-global` copies the shared prefix into a sibling
staging directory, installs exact versions there with scripts disabled by default, and
verifies package identity, bin metadata, targets and launchers before publishing.
Differing versions require explicit `--package`. Failures before publication
leave both live installs intact. Only then does npm uninstall run with an explicit
source prefix. Failed restoration preserves and reports backups. Copies do not
share mutable hard links. Directory names are installation keys; manifest names
determine eligibility for registry reinstalls. Linked and aliased packages still
contribute bin ownership, but are not migrated automatically. Absolute links and
links resolving outside the prefix are withheld from staged npm. After npm exits
and migrated artifacts pass verification, their original link text is restored
before publication. Occupied link paths or symlinked parent directories abort
publication. External projects are never copied or written; relative links resolve
to their original targets once published at the original location.

`--keep-shared --package NAME` holds both the shared migration lock and the osdk
global npm state lock. It checks installation keys, real directories, bin targets
and launcher ownership using symlinks on Unix and batch and existing shell
wrappers on Windows. An unselected link into a legacy package stops cleanup.
After confirming the retained commands can route through osdk shims, it moves
owned launchers and then package directories into a same-volume directory under
the source prefix. Failed moves roll back in reverse order. If a live path is
occupied during rollback, osdk reports the quarantine path and preserves it.
After interruption, the `.npm-keep-shared-*` directory records the original
relative paths of moved entries. The shared prefix stays read-only and neither
cleanup nor rollback runs npm. Direct npm processes do not take osdk's locks.

Node-to-Node migration (`--to`) also pins prefixes explicitly, independent of
activation variables and builtin defaults. Before installing, it resolves the
target prefix and backs up global `node_modules` and launchers inside that
directory, on the target volume. On Unix it also backs up man pages from the
resolved `share/man/manN` section directories. Before restoring, it verifies
that the managed prefix still resolves to that directory.
The backup preserves link text and the original junction or symlink type on
Windows. Junction backups use Rust's Windows path conversion when the backup
path exceeds `MAX_PATH`. On install failure, Windows tries an offline npm
uninstall of newly added planned packages. On Unix, osdk records successful
man-page symlink writes by the target npm process via callback-based `fs.symlink`
(including npm 8's `promisify(fs.symlink)`) and `fs.promises.symlink` before npm
can roll back its package tree. The rollback compares those records with the
snapshot and checks the actual section directory and the link's device, inode,
change time and target. It restores overwritten entries and removes added links
whose writes it can verify. An unexplained change to an original entry stops
the rollback.
The rollback then uses the backup to clean up leftover packages and launchers,
including packages with incomplete manifests. It restores original files and
links where they changed and reports the original install error. Failed rollback
keeps the backup and reports its path.

`--allow-scripts` requires shared migration and explicit `--package` selection.
It passes `--ignore-scripts=false` to override inherited ignore-scripts settings,
enabling npm lifecycle scripts for selected packages and their dependencies. Preview
still never runs npm; default skip messages explicitly retain the source and point
to this option. Reports distinguish preview and execution. Only unselected version
conflicts prompt for selection; selected packages show their replacement instead.
The target path appears once on its own line. Apply omits preview instructions,
and empty plans never suggest `--apply`. Source uninstall always uses
`--ignore-scripts`. Staging provides
file rollback before publication, not a script sandbox; external script side effects
cannot be undone.

Node `bin_names` accepts only `node`/`corepack`; directory placement no longer
assigns third-party ownership. The empty-directory fallback includes only `node`,
not a nonexistent Corepack. The separate routed-name set still adds bundled
package managers, preserving npm/npx fallback routing.

A builtin npmrc update advances only that file’s recorded hash, and only when its
current bytes still match the existing baseline. A newly generated config can be
added to an existing manifest; missing or corrupt old manifests are never rebuilt.
The installation tree is not re-baselined. Legitimate prefix refreshes therefore
do not trigger doctor drift, while existing npmrc edits or unrelated damaged
files remain detectable.

`reshim` maintains npm defaults before execution-target and ownership selection,
enumerating installed Node/npm separately. Selecting a system target therefore
does not skip managed installations or modify the external target.

System global diagnosis reuses managed invocation initialization and then resolves its separate native directory: the selected manager, restored child_env and effective native prefix/global-dir feed the shared read-only inspection together. Native directory resolution reuses the script policy configuration layers. An unknown directory produces a query location rather than an osdk shared-directory fallback. Version queries skip the added package inspection; post-install hints retain the child exit code.

On Linux, supply Node and npm 12 to test upgrades, reinstalls, script policy
and diagnostic deduplication. Add `--pnpm-root` to check pnpm 11 global build
permissions. The tests use local archives and retain exit codes and installed files.

```bash
osdk run npm-shim-global-mode --shim target/debug/osdk-shim \
  --node /path/to/node --npm-root /path/to/npm-12 \
  --pnpm-root /path/to/pnpm-11 --work-dir /path/to/new-state
```
