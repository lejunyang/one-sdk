# Activation, Shims, and Lockfile Implementation

This page documents behavior in the current source. The main entry points are the [CLI command orchestration](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs), [activation renderer](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/activate/mod.rs), [shim generator](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/shim/mod.rs), [shim process](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-shim/src/main.rs), and [lockfile module](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/lockfile.rs).

## Activation does not install or mutate its parent process

`osdk activate <shell>` only prints shell code; the caller must `eval` or source it. Bash uses `PROMPT_COMMAND`, Zsh registers `precmd_functions`, Fish listens for `PWD` and `fish_prompt`, and PowerShell wraps the `prompt` function. All four are **prompt-level**: the hook runs at most once per rendered prompt, not several times per typed command. Every implementation invokes the hook immediately, without waiting for the first directory change. See [`commands::activate`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs#L1847) and [`activation_script`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/activate/mod.rs#L48).

The PowerShell wrapper preserves an existing `prompt`: activation captures whatever `prompt` is installed (falling back to the builtin default), calls it after its own hook, and `osdk deactivate powershell` puts it back. Oh My Posh, Starship, and hand-written prompts therefore survive activation. Earlier versions used `PostCommandLookupAction`, which fires on every *command lookup*, so a ten-iteration loop re-ran the whole activation 22 times; it is now the prompt-level hook described above.

Each hook invocation runs `osdk hook-env`. `compute_env_delta` resolves the
installed versions for the current directory and collects their bin directories
and environment variables. The CLI adds shared cache and enabled model-provider
variables. In the shell, the refresh replaces the previously inserted PATH
segment at its current position, restores variables whose scope ended, and
sets the variables for the new directory. Entries added between prompts, such
as a venv prefix, keep their place.

`OSDK_ADDED_PATH` holds the inserted segment in the shell's PATH format.
`OSDK_ADDED_PATH_MATCH` holds `ordinal/count`, with both numbers starting at
one. Matching slides by one entry at a time, so overlapping matches count.
If the number of matches agrees with the record, refresh replaces the recorded
occurrence and deactivation removes it. When the record is unusable or the
segment can no longer be identified, the existing PATH entries are preserved.
A refresh with a new segment then prepends it and records its location.

When either Zsh's `PATH` or its tied `path` array is already unique at activation, the
inserted segment still takes priority. Activation records each entry displaced
by deduplication and its surviving neighbors in `OSDK_ZSH_PATH_MOVED`. After
matching the corresponding segment, all four shells and the native reader restore
each entry after its former left neighbor, or before its former right neighbor
if the left one is gone. Entries originally without either neighbor return
to the segment's slot. If all original neighbors have disappeared, the entries
go at the end of PATH. An entry sharing a directory with the inserted
segment always returns. A duplicate of any other directory returns only
while that directory remains on PATH after removing the inserted segment. This
also preserves deletions made after a child shell inherits the activation. A
skipped entry does not affect the positions of restored entries. The displacement
record is replaced or cleared with its owning segment. When `osdk exec` and tasks rebuild a child's PATH, they
pass along a record for the newly prepended segment. Descendants can then
remove that segment while keeping entries already restored to inherited PATH.
An explicit task `env` PATH replaces that path for shell, argv and Lua steps.
Their children carry no insertion record for the outer or current project.

Only entries actually displaced during Zsh activation get a displacement
record. Manual deletions and later Zsh deduplication can produce the same
PATH. Refresh, deactivation, and native readers use the inserted segment and
any existing displacement record. Entries folded by later deduplication may
be lost. See [the shell activation limitation](../guide/basics/shell).

The native reader (`ambient_path`) applies the same rules before computing
the PATH for dotenv/JSON exports, `exec` without `--tool`, and tasks. It reads
both native Windows and Git Bash drive spellings. Each reader preserves the
order and spelling of the remaining entries. PowerShell started from Git Bash
recognizes the inherited inserted segment the same way, and deactivation or a
refresh withdraws it. Legacy sessions with just
`OSDK_ADDED_PATH` use the first full match. Sessions carrying
`OSDK_ORIGINAL_PATH*` still restore that snapshot once in the shell; native
readers use it until the shell migrates. Other managed variables are restored
from `OSDK_ORIG_<KEY>*` and `OSDK_MANAGED_ENV`. Before applying a task's
`env`, the runner restores variables the current project no longer manages.
It removes their records from the child environment so nested invocations
cannot restore them again. Records for variables still managed remain intact.

The first task to inject `JAVA_HOME` saves its original value and presence for
children even without shell activation. Later tasks keep that snapshot. An
explicit `JAVA_HOME` in a task or a Lua `exec` releases Java ownership for that
child. Task and Lua `env` tables cannot replace `OSDK_MANAGED_ENV` or the
`OSDK_ORIG_JAVA_HOME` value and its `_PRESENT` and `_SET` flags.

## Resolution order and shim priority

Active versions use the shared `resolve_active_config` / `resolve_selection` path. `settings.precedence.tool_order` ranks source kinds and selects the nearest declaration within each kind; `tool_conflicts` controls conflict checking. See [resolution](./resolution#configurable-declaration-precedence) for project extends, native files and global layers. Explicit versions and lock replay bypass this ordering.

Plain `osdk current` checks a managed runtime against its local version list
after lock selection. It expands aliases for matching and displays the first
installed asdf or pyenv choice in its original spelling. A tool can be installed
without a launcher. Dynamic packages, `system`, unpinned LTS selectors and
unreadable lists get no missing label. In `--sources --json`, managed selections
always have `executable: null`, even when installed.

Activation, shims, `osdk current` and `osdk where` share the installed-version matcher. Java
and Python resolve their distribution or implementation identities first.
Rust matches custom toolchain names verbatim, including names shaped like
versions such as `1.98.0-local.1`. Numeric version fallback searches release
versions. Other tools try the full selector before retrying without a
distribution prefix.
Rust's `stable` resolves by channel identity, accepting either `stable` or
the registration qualified by the isolated rustup home's configured host.
Rust runtime selection and install reuse check the same toolchain directory.
Abbreviated targets are resolved by isolated rustup's `which` with automatic
installation disabled. With only a completion marker left, the Cargo shim
reports the missing toolchain and `osdk install` restores it. Install reuse
also checks the compiler and the requested components and targets in rustup’s
local inventory. The completion marker is written once those checks pass.
At runtime, a valid lock binds an Android package by its exact identifier.
Version aliases apply when resolving the declaration before the lock takes effect.

Project and global selections each start from configuration. `osdk use <tool>` writes the nearest project configuration, creating `osdk.toml` in the current directory when none exists, then upserts the actual tool and injected runtimes into the current-platform lock. `osdk use --global <tool>` writes `config.toml` in the user config directory without changing the current project lock. For project-aware `npm:<package>`, local `use` also updates the real Node project's package manifest, native lock, and curated launchers. `use --global npm:<package>` instead updates `$OSDK_CONFIG_DIR/osdk.lock`, as does global `go:<path>`. [`config_edit`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/config_edit.rs) publishes one configuration through a unique temporary file, sync, and replace. Project `use` snapshots configuration and `osdk.lock` under a project-identity process lock and restores both if any metadata publication fails; an already completed shared tool installation remains reusable. Global npm mutation uses a separate global-state lock to serialize its user lock, shims, and configuration. Global Go config and lock remain separate atomic replacements.

Activation uses shim-first PATH ordering, but inserts the shim directory only if at least one generated shim and an active real bin directory exist. Package-manager paths follow it, then Node, then other runtimes; see [`prioritize_managed_paths`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/activate/mod.rs#L300). Unix shims are symlinks to `osdk-shim`. Windows emits a `.cmd` wrapper and an extensionless Git Bash launcher. The extensionless launcher is a hard link when possible, with a copy of `osdk-shim.exe` used across volumes or when hard links are unavailable. A keep-shared npm migration recognizes both the current launcher file and copies with identical bytes. Before invoking a managed `.cmd` or `.bat`, `osdk-shim` resolves its Windows short path so `cmd.exe` can execute installations whose full path exceeds legacy `MAX_PATH`; argument, standard-stream, and exit-code forwarding stay unchanged. Installs generate shims and `reshim` rebuilds them. A missing shim binary is only a warning: activation can still expose real bin directories.

The shim reloads configuration and selects an installed version for its current working directory, without network access. Managed execution puts the resolved backend bin first and keeps sibling shims reachable. Resolved targets are checked for dispatcher identity to prevent recursion. JavaScript package managers also receive managed Node. Dependency-fetching npm, pnpm, Yarn, Bun, and Deno commands run a registry preflight before execution. Bundled npm/npx can be routed from Node, but the Node backend does not take ownership away from the independent npm backend. See [`routed_bin_names`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/shim/mod.rs#L25) and [`osdk-shim::real_main`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-shim/src/main.rs#L27).

For host fallback, the shim finds the owning backend from its declared executable
names, published installation commands and package-manager routing. Standard JDK
tools across releases, including `native2ascii`, `jaotc` and `jwebserver`, and known
rustup proxies still identify the owner of a leftover shim.
An installed version publishes shims for optional companions only when it provides them.
A routing conflict without a precedence rule, a dynamic owner, or an eligible
native global owner blocks fallback. The redirected npm prefix does not own
the `node`, `npm`, or `npx` runtime shims. For `corepack`, pnpm, Yarn and Bun,
the shim uses the npm global launcher only if a Node selection can supply its
runtime and the selected tool has no applicable launcher. A selected Node
that lacks the optional Corepack launcher can run npm-global Corepack using
that Node. A system Node can also supply the runtime for shared Corepack.
Shared package managers follow the same registry preflight as managed tools.
Yarn's major version comes from its own package metadata.
Missing selections for these npm-global launchers leave the host
route available, and invalid or unavailable Node selections report an error.
After resolving declarations, the shim searches the original
PATH, skips osdk-owned paths and dispatchers, and restores the owner's native
environment. General commands run without a version probe. Node, npm and Go
retain their runtime checks. On Windows, npm/npx runs the JavaScript entry
under `node_modules/npm/bin` directly through Node.
See [the shim fallback contract](../guide/config/tool-selection#unselected-shims).

Isolated and global `npm:<package>` installs record commands found under their
controlled install roots and relative paths in an inventory. A real-project
install instead validates bins declared by the requested package and publishes
a curated `.osdk/npm-bin/generations/<identity>/bin` directory. Trusted project
activation exposes that validated generation, never the complete
`node_modules/.bin`. At startup, the shim
scans managed inventories to recover backend ownership and adds managed Node to that
backend's PATH. With multiple backend owners, runtime dispatch routes only when
current configuration selects exactly one; otherwise it refuses to choose. CLI
generation removes ambiguous managed shims and errors for multiple installed
backend owners. `reshim` first excludes every conflicting name from a shared
ownership snapshot, publishes the remaining static, dynamic, system and native
global entries, reconciles away ambiguous shims, then reports all conflicts with
a nonzero exit status. Versions and file locations are collected only on the
diagnostic path, adding no scans to shim startup. Multiple versions of one backend are resolved
by active version selection and are not an owner conflict. See
[npm developer tool implementation](./npm-tools#isolated-global-install-identity-shims-and-conflict-rejection).

osdk-owned dynamic `npm:<package>`, `cargo:<crate-or-https-url>`,
`go:<module-or-command-path>`, and `github:owner/repo` installs use
`.osdk-install.json` schema 1. Its nested `identity` records `tool`, `version`,
`platform`, `scope`, `material_options`, `dependencies`, `materials`, and the
canonical `b3-v2:` `install_id`. That fingerprint is part of the physical root,
so same-backend/version variants can coexist. Before activation adds paths or a
shim executes a command, osdk derives the exact configured identity and selects
only its root. Reuse, `where`, uninstall, and `reshim` use the same selection. A
missing, legacy, or mismatched identity fails closed; `.osdk-tool.json` is legacy
detection only, and neither its schema 1 nor schema 2 authorizes execution. This
is distinct from the bin-owner ambiguity check above. Project-managed npm
activation remains on the separately validated `.osdk/npm-bin` generation. A
Cargo native candidate has additional receipt, metadata-seal, binary-digest,
and exact Rust version/platform plus bounded build-critical runtime checks; see
[Cargo developer tool implementation](./cargo-tools).
A Go native candidate applies the same boundary with its exact managed Go
version/platform and bounded build-critical runtime identity; see
[Go developer tool implementation](./go-tools).

## Trust boundary

CLI initialization checks trust by **command scope** before loading the project configuration; the shim filters the same full requirement set down to the keys it reaches itself. Scopes: install commands check the verification switches in `settings`, `sources`, `registries`, and `tools.allow_builds`; `run` checks `[task]`; `pkg apply` checks only the `[sys.pkg]` entries that apply on this machine; container operations check `[container]`; `models` are never checked. Identity is the canonical file path plus a BLAKE3 hash of the normalized TOML of the governed keys, so editing governed content or moving the repository invalidates the record while other edits do not. `OSDK_TRUSTED_CONFIG_PATHS` can authorize canonical files or directories. See [`trust.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/trust.rs).

The CLI and standalone shim use the same system-package schema and host filters when hashing an approval. Only the CLI builds the package-manager discovery and installation code.

## `osdk.lock` read semantics

The current writer uses schema 4. It adds an optional typed `native` table for
delegated compiled tools with the managed runtime id, exact runtime version,
and a `version-only`, `immutable-revision`, or `floating-ref` replay grade. A
Cargo registry entry also records its canonical, credential-free sparse HTTPS
index in `native.source`; a Cargo Git entry must not carry that field.
Go entries record their canonical selected proxy in `native.source` and their
discovered module root in `native.module`; both are required for truthful
version-only replay.
Established schema 1 through 3 locks remain readable for non-native tools and
upgrade on their next successful write. Because those schemas cannot express
runtime binding, `cargo:` and Go-module `go:` entries in schemas 1 through 3
fail with an actionable request to regenerate the lock as schema 4. Native
metadata is restored as internal request options and is never duplicated in
the public `options` table.
Native Cargo and Go candidates also revalidate provider receipts, metadata
seals, binary digests, and their exact managed runtime identity before reuse or
execution.

A project lockfile is `osdk.lock` in a project root or one of its ancestors. [`find`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/lockfile.rs#L255) walks from the current directory toward its ancestors and selects the nearest existing file. Only `osdk install` with no tool arguments and no `-o` attempts to consume this project-lock path. Explicit tools or any `-o` bypass the read and gather requests from arguments/configuration. A bare install filters locked and configured requests whose active `[tools]` entry has `lazy = true`; `--include-lazy` keeps them. If an earlier default install created a lock without those entries, `--include-lazy` supplements the replay from current lazy declarations while retaining exact locked requests, then rewrites the complete current-platform result. When collection happens inside a project, `tool_origins` removes requests contributed only by user-global configuration; a bare `install` outside a project retains them. If a project install resolves configuration because the current-platform section is absent or `-o` was supplied, a successful batch rebuilds that platform's tool table from the exact results; explicit tools still write no lock. This filter does not change storage: project and global selections still reuse the same static tool version in the user-level install pool. Separately, `use --global npm:<package>` and `use --global go:<path>` maintain `osdk.lock` in the user configuration directory. That user lock does not participate in ancestor lookup and is not an input to argument-free project `install`.

Loading parses the whole TOML document and accepts established lock schemas 1 through 3 plus current lock schema 4; other versions are rejected. It first prefers the current platform key. When that complete platform section is absent, no-argument `install` and `lock` look across the other platform sections for exact versions that still satisfy each current selector: one consistent version is inherited, multiple compatible locked versions are an explicit error, and no compatible version falls back to normal configuration resolution. Only the version number crosses platforms; artifact URLs, filenames, checksums, and npm/native/pypi/conda metadata are resolved again and written for the current platform. An existing current-platform section remains an authoritative complete replay snapshot. A non-npm tool with a generic artifact table becomes a request for its saved version string with internal artifact URL, filename, optional checksum, and subdirectory options; npm tools explicitly cannot carry a generic artifact receipt. A lock-schema-3 or schema-4 npm tool restores public options plus package, installer, scope, optional exact Node version, and native-lock identity; the main lock has no graph payload or path. Lock schema 2 remains a compatibility-read format: its npm entry identifies `osdk.lock.d/npm/<sha256>.yaml`, and the complete graph is injected as an internal option only after size, symlink, UTF-8, and SHA-256 validation. This legacy lock-schema-2 graph sidecar is unrelated to `.osdk-install.json` schema 1. A lock-schema-1 file containing npm entries is not consumed and must be regenerated. Most backends save an exact version, while a floating Rust channel is still interpreted by rustup at install time. A complete current-platform replay uses `version` directly; when the current platform section is absent, another platform's `version` is eligible for inheritance only when it satisfies the current configuration selector, and the new section still records that current selector as `request`. For backends with generic artifact receipts, a locked checksum is verified on fresh or forced reinstall when one exists; with no digest/evidence and `require_checksums=false`, installation may still proceed without cryptographic integrity verification. The normal CLI reuses an already complete installation before entering the pipeline, without checksum revalidation; dynamic npm/GitHub/Cargo/Go reuse additionally requires the exact `.osdk-install.json` identity. Only an invocation that actually reaches the pipeline can reverify requested attestation on its complete-install fast path. Lock evidence itself is not verification input. Top-level model records are written by `model sync`, but no-argument `osdk install` currently consumes only platform tool records and does not restore models from them. See [npm developer tool implementation](./npm-tools) for npm metadata, install-identity schema 1, and legacy lock-schema-2 sidecar compatibility boundaries.

Task `tools` dependencies use the same current-platform lock requests when a
matching backend is present, including their internal replay metadata. A missing
lock entry falls back to the active `[tools]` declaration. Before installing,
the runner first validates every key in the complete task plan, checks local
inventory without a network request, and applies the install trust scope only if
something is actually missing. Installation reuses the ordinary batch pipeline,
so runtime dependencies, verification, identity checks, and shim generation do
not have a task-specific second implementation.

Platform keys are `os-arch`, with an additional `-musl` suffix for Linux musl. `osdk lock` honors a Node `arch` option when choosing the target platform key; ordinary `upgrade` writes the current host platform key.

## `osdk.lock` write semantics

[`project_lock_path`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs#L614) chooses the target. If a project config was loaded, the lock is written beside it. Otherwise an existing nearest-ancestor lock is reused; if none exists, `osdk.lock` is created in the current directory.

[`merge_resolved`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/lockfile.rs#L771) reads the complete existing file and preserves other platform sections and top-level model entries, but it **clears and replaces the entire tools table for the target platform**. Consequently, `osdk lock node@20` is not a one-entry merge: tools omitted from this resolution are removed from that platform section. Project `use` instead upserts and preserves other tools on the same platform while recording automatically injected Node, Rust, Go, or uv runtimes. Project-aware npm also records installer, scope, and native-lock identity; Go records its exact runtime and module/source identity. Global npm and Go `use` likewise upsert the user lock. Writes always use lock schema 4, including public options that are replayed into later requests and checked against dynamic inventory identity. Established non-native schema 1 through 3 locks remain readable and upgrade on their next successful write. There is deliberately no migration for unpublished pre-schema-4 `cargo:` or Go-module `go:` entries: they must be regenerated. Native replay metadata is restored through internal request options and is never duplicated in the public options table. A schema 1 lock containing npm entries remains rejected for consumption or writing. A schema-2 npm sidecar is read back and validated before migration; current writes atomically replace only the main lock, create no new sidecar, and do not delete an old one. Internal `__osdk_*` options are not serialized. Locally linked Rust toolchains are rejected because they cannot form reproducible remote artifacts. Model synchronization instead uses `merge_model`, replacing only the same-name `[models]` entry while preserving platforms and other models, but it likewise refuses to migrate schema 1 npm entries.

Saving serializes the full document, writes a unique sibling temporary file containing the PID and a process-local serial, syncs it, replaces `osdk.lock`, and also syncs the parent directory on Unix. General project-lock writers such as `lock`, `upgrade`, and config-fallback `install` still have **no common process lock**: two different commands can both read old state and the last successful replace may overwrite the other's merge. Readers take no shared lock either. Project `use` is a local exception: ordinary tools and project npm share a project-identity `project-metadata` lock and snapshot/rollback configuration plus lock inside that transaction. Global npm `use` holds `global-npm-state.lock`; global Go `use` does not yet share that multi-file journal/lock.

## Boundaries to keep in mind

- “Global” means an osdk-controlled user-level selection. Global npm and Go-tool `use` write a user `osdk.lock`, but never rewrite the current project lock. npm uses a distinct global install scope; Go tools keep the same identity-qualified native install roots across project and global selection.
- Managed activation selects installed versions only. A missing match is skipped; activation never installs it. Opt-in `system` selects an existing external execution target instead; see [system tools](../guide/config/tool-selection#system-tools).
- A lockfile records the saved resolution and backend-specific reproduction identity. Project `use` serializes and transactionally publishes its own config/lock update, but other project writers do not yet share one lock. The global npm `use` user-lock write runs under its dedicated state lock. Floating Rust channels are not immutable versions. Reinstallation applies currently available or policy-required verification; a complete installation is not checksum-rehashed.
- The trust store also uses temporary-file rename without a read-modify-write lock, durability guarantee, or portable replace-atomicity guarantee, so concurrent trust/untrust operations can lose updates.


With opt-in `system`, external executable paths remain outside managed receipts and lock entries. Activation and shim dispatch share the execution target; current/ownership discovery in prefer mode does not probe. Explicit managed versions and lock replay do not silently switch to a host executable.
