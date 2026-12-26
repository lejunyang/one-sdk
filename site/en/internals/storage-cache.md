# Storage, CAS, Cache, and Cleanup Implementation

osdk separates persistent installation state, content-addressed objects, and disposable caches. Directory resolution is in [`dirs.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/dirs.rs), CAS behavior in [`store/mod.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/store/mod.rs), and link selection in [`store/link.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/store/link.rs).

## Directory boundaries

The default layout is below. The data and cache roots are overridable, while store and installs also have dedicated overrides; the remaining paths are derived subdirectories:

- `<installs>/<tool>/<version>`: materialized fixed-backend SDKs; `<installs>` defaults to `<data>/installs` and can be overridden by `OSDK_INSTALL_DIR`.
- `<installs>/<dynamic-tool>/<version>/b3-v2-<digest>`: fingerprinted roots for osdk-owned isolated dynamic tools.
- `<installs>/npm-global/<package>/<version>/b3-v2-<digest>`: fingerprinted roots for `use --global npm:<package>`. Older version-only roots containing `.osdk-tool.json` are detected as legacy state but never reused or executed.
- `<data>/models/<name>/snapshots/<snapshot>`: materialized model snapshots.
- `<data>/model-refs/<root-id>.json`: exact model snapshot references by project.
- `<data>/store/<aa>/<bb>/<blake3>`: CAS shared by SDK and model files.
- `<data>/shims`: command shims.
- `<cache>/downloads`: downloaded tool archives and checksum/source/attestation sidecars.
- `<cache>/tmp`: installation extraction scratch space.
- `<cache>/remote` and `<cache>/sources`: remote metadata and source-probe caches.
- `<cache>/pkg`: native downstream package-manager and model-client caches.
- `<cache>/npm/v1/cache` and `<data>/store/npm`: the cache/store shared by npm-backed isolated, project, and global npm tools; each real project or controlled install root still keeps its own native lock.

`Dirs::ensure` checks the five root paths before creating missing directories during CLI initialization. If a root points to a file, the check fails before any directories are created. Permission errors can still interrupt creation partway through.

Store and installs default to the same data volume so hardlinks work. `OSDK_STORE_DIR` may put the store on another volume, which can force materialization to fall back to reflink or copy.
Each dynamic root contains `.osdk-install.json` schema 1. Its nested `identity`
contains `tool`, `version`, `platform`, `scope`, `material_options`,
`dependencies`, `materials`, and canonical `b3-v2:` `install_id`. This identity
drives reuse, activation, shim dispatch, `where`, uninstall, and `reshim`; sibling
identities may coexist. Project-managed npm state under `.osdk/npm-bin` remains a
separate project-owned layout.
For Cargo developer tools, the fingerprint also binds the exact managed Rust
tree and registry/Git materials. Installation uses a sibling stage with private
`home`, `cargo-home`, `target`, and `tmp` directories; those workspaces are
deleted before only the validated `bin` output and native metadata are published.
For Go developer tools, the fingerprint binds the exact managed Go runtime,
selected proxy/module root, tags, and allowlisted build environment. Private
home/GOPATH/temp directories stay in the sibling stage, while module and build
caches are shared under `<cache>/pkg/go-mod` and `<cache>/pkg/go-build`.

## SDK pipeline and locking

Archive backends enter [`pipeline::run_with_attestation`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs#L129) in this order:

1. Fixed backends acquire a blocking exclusive process lock at `installs/<tool>/.locks/<version>.lock`. Dynamic backends acquire an identity-qualified lock and keep it through backend-specific finalization.
2. Check `.osdk-complete` under the lock. Normally osdk reuses a complete install, reverifying requested attestations and merging evidence. With `--force`, fixed tools keep the previous directory during preparation and hold the version lock through [replacement or rollback](./installation).
3. Remove a stale partial directory for that version.
4. Reuse or download the `<cache>/downloads/...` archive and verify checksum/attestation.
5. Extract under `<cache>/tmp/...-<pid>`.
6. Ingest regular files into CAS, materialize the install tree, and write `.osdk-manifest.json`.
7. Run the backend finalizer for a newly materialized fixed tool, then write the artifact receipt and `.osdk-complete` last.

Node uses the same finalizer for a locked archive and a normal download.
It checks the host command path, file length and platform execution rules
before npm or Corepack setup. On Unix, this includes checking the current
user's execute permission on that path. Failure discards the candidate. This check
does not run the binary or verify its format.

The lock covers download, verification, extraction, CAS writes, materialization, and the complete marker. Fixed backends serialize the same **tool/version**; dynamic backends serialize only the same full install identity, so sibling identities can proceed independently. [`FileLock`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/lock.rs) is held until the function returns and released on drop. Delegate backends that invoke an upstream manager do not necessarily enter this shared archive pipeline, so this lock is not an unconditional guarantee for every backend.

`doctor --verify` compares `tool` and `version` in `.osdk-manifest.json` with
the backend ID and decoded directory version for fixed tools. Registered
aliases are accepted. For each dynamic install, the comparison uses the
identity in `.osdk-install.json` validated against its path, since the root
directory name is a fingerprint. File checks still use the installed tool's
rules after a mismatch. Unlisted files do not count as drift.

For files materialized with `symlink`, the manifest stores the original hash.
`doctor` derives the absolute object path from the configured store and a valid
BLAKE3 digest, checks the link target, and hashes an independently opened
object handle. The store root, both shard directories and the object must be
free of symlinks and Windows reparse points. Without a trusted store, the
file-only verifier still treats a link in place of a regular file as drift.

The managed npm prefix refresh checks a linked `npmrc` against the same
store and digest before replacing it with a regular file. It updates only
that entry in the install record. On Windows, the writer stages the new
file and moves the verified link aside under the defaults lock. The two
renames leave a short gap for readers outside the lock. If publication fails,
the writer tries to restore the link and keeps the backup if restoration fails.

Killing the installer releases its lock without guaranteeing restoration
of the previous directory. A fixed install with both a version lock file and
a recorded receipt digest must also have a regular `.osdk-complete` file.
A link or an unverifiable marker stops lock publication. No backup is
automatically selected or restored.

For fixed archives, the optional `artifact_receipt_hash` holds the BLAKE3
digest of the exact bytes in `.osdk-artifact.json`. This generated receipt
has no CAS object. In-place manifests can track the same file in `files`.
Verification and lock writes use the existing record, with no backfill
from the current receipt. Comparing two local files cannot establish origin
if both have been rewritten.

When writing a lockfile, osdk opens an existing fixed-tool version lock
read-only and tries to hold a shared lock while reading the receipt.
An active exclusive installer lock causes an immediate error. If a version
lock first appears during the read, osdk discards that result too. This
check creates no files or directories for uninstalled versions.

## CAS writes and materialization

The CAS key remains the BLAKE3 hash of the bytes. On Unix, `ingest_file` tries to move a complete extracted file into place without replacing an existing object. Cross-volume ingestion and `ingest_preserve` use a unique temporary file in the destination shard. If a concurrent publisher wins, the loser verifies the winning object's hash before reusing it. Windows retains its existing rename and copy behavior.

`Cas::ingest_tree` reads Unix modes from extracted SDK files or staged skill files. Skill packages record only paths and contents. Staging creates new files without copying source permissions.

When the incoming file and the stored object have different modes, osdk copies the object into a private file in the destination directory, sets permissions through its open handle and renames it into place. Matching modes follow the configured link policy. If an old destination cannot be unlinked, tree installation stops before a copy could write through that link. Neither case calls chmod on a shared inode or through a symlink.

When ingestion finds a damaged Unix object, it locks that inode, rechecks its identity and bytes, and verifies a private replacement. The replacement retains the old ordinary permission bits for existing symlinks. Repair stops if ownership would change or the old mode would grant more read or write access than the fresh source allows. Hardlinks to the damaged inode require reinstalling the affected versions.

Models use [`ModelStore::publish`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/model/mod.rs#L174). It acquires `models/<name>/.locks/<snapshot>.lock`, verifies size and optional SHA-256, uses `ingest_preserve` so downloaded sources remain intact, materializes into a PID-scoped temporary snapshot, writes both CAS and model manifests plus a completion marker, renames into the final snapshot, and updates `current.json` through a temporary file plus rename. This lock serializes one model snapshot, not a model-wide or global store operation. Different snapshots of one model can publish concurrently and race with last-writer-wins behavior on `current.json`; model removal takes no corresponding model-wide lock and can also race with publication. These renames have no fsync/durability or portable replace-atomicity guarantee.

[`materialize`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/store/link.rs#L132) uses hardlink, then reflink, then copy in `auto` mode on one filesystem. Across filesystems it tries reflink and then copy. Explicit hardlink and reflink modes also fall back to copy. Symlink is opt-in only. The manifest records each regular file's CAS hash and mode, plus symlink targets, and supplies GC reachability.

## No cross-manager package CAS

The CAS deduplicates verified, extracted SDK files and model files. It does **not** parse, ingest, or deduplicate project dependency packages across npm, pnpm, Yarn, Bun, Deno, pip, Go, Cargo, Maven, or Gradle. npm-backed `npm:<package>` operations share `<cache>/npm/v1/cache` and `<data>/store/npm`, while pnpm uses its downstream cache/store paths; none of those package contents enter the BLAKE3 SDK CAS.
Cargo developer-tool source and build data is likewise stage-private and is not
promoted to a shared Cargo cache or the CAS; the final fingerprinted root retains
only published binaries and osdk metadata.
Go module and build data use the Go-owned caches above and likewise never enter
the BLAKE3 SDK CAS; a published Go-tool root retains only validated binaries and
osdk metadata.

[`cache_env`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/cache/mod.rs#L23) and backend `exec_env` methods only redirect each manager's native cache to a separate child of `<cache>/pkg`, including npm, the pnpm store, Yarn, Bun, and Deno. Variables are injected only when the user has not set them, except that a value managed by a previous osdk hook can be refreshed. Sharing a parent directory does not unify content protocols: there is no cross-manager package CAS or cross-manager blob deduplication.

## Download policy and cleanup

See [Caches and Cleanup](../guide/maintenance/cache). `cache/downloads.rs` records exact consumed download paths, last use and successful commit status. The shared lease at `<cache>/download-policy-v1/active.lock` is never deleted with downloads. Exclusive trim only unlinks regular files and fixed sidecars after boundary checks. The backend `install` wrapper includes post-processing; model leases cover resolve, concurrent downloads and publication. Existing per-model-file locks still serialize identical downloads.

Policy never invokes CAS GC or removes store blobs, installations, native manager stores or metadata. Cache-root/download symlinks and reparse points, and overlap with persistent roots, are rejected. Processes running this version coordinate; older versions and external writers do not follow this new lock protocol. Model `ingest_preserve` copies the original into CAS; default snapshots hardlink CAS, commonly giving two physical entities at three paths. Copy/cross-volume materialization can create more copies; logical path sizes cannot measure hardlink/reflink physical usage.

Offline model replay scans canonical snapshot paths, cross-checks both manifests and identity/path/hash/size, then verifies CAS BLAKE3 and available SHA-256. CAS sources are never registered as downloads. Missing materialization is rebuilt in a sibling stage after rejecting extra/edited data. The old tree stays in a unique rollback location until replacement and the current record commit; failure restores it (or reports the retained location if rollback itself fails). Original unique content and blobs are preserved. Only recorded file sets can be replayed; removal/GC does not permanently pin orphan content for offline reinstall.

`cache clean` validates the download, uv, and pip paths before cleaning them in that order. The downloads stage takes osdk's own exclusive lease and exits immediately if an osdk install holds it.

uv 0.8.19 introduced a shared lock on `<cache>/pkg/uv/.lock` during installation. Native clean preserves the cache root and lock file starting in uv 0.13.1, so osdk delegates clean from that version onward. If managed uv cannot launch or is between 0.8.19 and 0.13.0, osdk tries an exclusive lock on the same file without waiting, then removes the entries while preserving the root and lock. A detected version older than 0.8.19 produces an upgrade message. [0.8.18 initialization](https://github.com/astral-sh/uv/blob/0.8.18/crates/uv-cache/src/lib.rs#L314-L352) · [0.8.19 shared lock](https://github.com/astral-sh/uv/blob/0.8.19/crates/uv-cache/src/lib.rs#L397-L413) · [0.13.1 clean](https://github.com/astral-sh/uv/blob/0.13.1/crates/uv-cache/src/lib.rs#L544-L589)

`cache prune` leaves entry selection to managed uv 0.8.19 or later. For both delegated commands, osdk resolves the validated cache path to an absolute path in its own working directory and passes it to uv through `--cache-dir` and `UV_CACHE_DIR`. Both commands ignore uv configuration files and `UV_NO_CACHE`. Native failures surface uv's diagnostics and stop cleanup. Coordination depends on other processes participating in the cache lock and on filesystem support for that lock.

`cache fetch` registers the download copy by SHA-256. The caller keeps a separate output file outside the cache, with no install or CAS record.

### Downstream cache cleanup scope

| Cache and default location | `cache clean` | `cache prune` | Native command and concurrency evidence |
| --- | --- | --- | --- |
| osdk downloads, `<cache>/downloads` | Clean under an exclusive downloads lease | Preserve | osdk installs and pulls hold shared leases |
| uv, `<cache>/pkg/uv` | Delegate to uv or clear entries under the same lock | Delegate to uv | Lock protocol and version boundaries above |
| pip, `<cache>/pkg/pip` | Warn, then clear directly | Preserve | pip 26.2.1 `cache purge` unlinks files individually and does not wait for external pip installs. [pip source](https://github.com/pypa/pip/blob/26.2.1/src/pip/_internal/commands/cache.py#L165-L223) |
| npm, `<cache>/pkg/npm`, `<cache>/npm/v1/cache`, and `<data>/store/npm` | Preserve | Preserve | npm 11.4.2 offers `cache clean --force` and `cache verify`. Its documentation describes cache integrity. Waiting for concurrent installs was not verified. [npm documentation](https://docs.npmjs.com/cli/v11/commands/npm-cache) |
| pnpm store, `<cache>/pkg/pnpm-store` | Preserve | Preserve | pnpm 10.12.4 offers `store prune`. Cleanup during external installs was not tested. [pnpm documentation](https://pnpm.io/cli/store) |
| `PNPM_HOME`, `<data>/global/pnpm` in managed execution and `<cache>/pkg/pnpm` in `cache env` | Preserve | Preserve | Installation root for global packages and commands |
| Cargo, `<cache>/pkg/cargo`, and `<data>/cargo` for Rust shims and exec | Preserve | Preserve | Cargo home holds executables and configuration. `cargo clean` clears build output. [Cargo documentation](https://doc.rust-lang.org/cargo/commands/cargo-clean.html) |
| Gradle, `<cache>/pkg/gradle` | Preserve | Preserve | Gradle User Home holds configuration, wrappers, and runtime state. Concurrent cleanup was not verified. [Gradle documentation](https://docs.gradle.org/current/userguide/directory_layout.html) |
| Go, `<cache>/pkg/go-mod` and `<cache>/pkg/go-build` | Preserve | Preserve | `go clean -modcache` and `go clean -cache` clean these separately. Concurrent cleanup was not tested. [Go documentation](https://pkg.go.dev/cmd/go#hdr-Remove_object_files_and_cached_files) |
| Yarn, Classic cache at `<cache>/pkg/yarn-classic` and managed global folder at `<data>/global/yarn`. Berry follows project configuration. | Preserve | Preserve | Both generations offer `yarn cache clean`. Concurrent cleanup was not tested. [Classic](https://classic.yarnpkg.com/en/docs/cli/cache) · [Berry](https://yarnpkg.com/cli/cache/clean) |
| Bun, `<cache>/pkg/bun` | Preserve | Preserve | `bun pm cache rm` can remove files that projects using Bun's global store link to. Concurrent cleanup was not tested. [Bun documentation](https://bun.com/docs/pm/cli/pm#cache) |
| Deno, `<cache>/pkg/deno` | Preserve | Preserve | `deno clean` clears shared execution and compilation caches. Concurrent cleanup was not tested. [Deno documentation](https://docs.deno.com/runtime/reference/cli/clean/) |

Both commands preserve alternate cache directories chosen by users, model-client caches under `<cache>/pkg/models`, and installed content.

## GC, removal, and the concurrency caveat

`Cas::gc_roots` scans SDK installations, model snapshots and staged skills for `.osdk-manifest.json`. It also reads `models/<name>/snapshots/<key>/.osdk-model.json`. Files with that model filename elsewhere are ordinary payloads. A malformed manifest, invalid hash, linked root or manifest, overlapping store and manifest roots, or traversal error stops the scan before deletion.

Roots may be absent on a fresh machine. Overlap checks resolve existing ancestors and reject broken links and unresolved `..` segments. GC does not follow links. It permits links inside a manifest tree, projections back into the same root and a model’s `current` alias. Other links could hide manifests and stop GC. A symlink target ending in a CAS object path also protects that hash.

Only regular files at `<store>/<aa>/<bb>/<hash>` qualify. The hash must have 64 lowercase hex digits and start with `aabb`. GC skips links, temporary files (including `.tmp` and `.tmp-<pid>`) and paths outside this layout. It checks names and references without rehashing file contents.

`osdk prune` and automatic GC after uninstall or snapshot removal take an exclusive lock on `<store>/.osdk-gc.lock` before scanning and hold it through deletion. SDK and skill tree ingestion and model publication share that lock from before the first object write until their manifests are visible. Model publication also holds it through the final rename and rollback. Multiple publishers can run together.

The CAS lock comes last, after any project registry, download, version or snapshot locks. No asynchronous work runs under it. The OS releases it when the file closes. Keep the lock file in place so processes use the same file. Previews neither create nor acquire it and may see in-progress writes.

Model sync registration and snapshot removal share `<data>/model-refs/registry.lock`.
Project pruning considers only that project's retired keys. Fresh snapshot
manifests record `prune_eligible`. For older snapshots the field defaults to false.
Registering or repairing an older snapshot leaves this protection in place.
An unreadable registration or a lock that cleanup cannot read stops pruning.
Removing the current snapshot requires all snapshots
under the name to be eligible and no view membership. Retained snapshot manifests
continue to protect CAS objects. A missing or moved project directory does not
expire its registration.
Unuse with `--keep-snapshot` atomically records the kept snapshot keys in
`.osdk-kept.json` under the model directory. Explicit `model remove` clears
the record when it removes the directory.

Coordination requires a filesystem with working file locks and processes using this protocol. Avoid concurrent changes by older versions or external writers. GC sees only the configured manifest roots. Independent installations with different data or install directories must use distinct stores.

Both `prune --dry-run` and cleanup use `Cas::gc_candidates`. The preview sorts by hash and prints at most 20 hashes with file lengths. Totals include all candidates. Execution runs a fresh scan.

GC leaves empty shard directories in place. A failed removal stops the command with an error. Earlier removals are not rolled back.
