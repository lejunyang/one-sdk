# Installation pipeline

`osdk` separates version resolution from artifact installation. The CLI owns request orchestration, concurrency, and shims; each backend builds an installation plan; the shared pipeline downloads, verifies, extracts, ingests into CAS, and commits the installation.

## CLI orchestration

[`install_requests`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs) merges `-o key=value` options and installs different tools with bounded concurrency from `[settings].jobs`. Each request enters [`install_one_without_shims`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs):
If the request set contains npm, pnpm, Yarn, or `npm:<package>` without Node,
the CLI first injects Node. Scheduling completes every Node request serially
before admitting the remaining requests to bounded concurrency, preventing a
dynamic npm tool from racing its runtime.
The same orchestration requires exactly one exact managed Rust request for any
`cargo:` tool. Rust resolves and installs before Cargo tools enter the concurrent
remainder, and its exact result is bound into each Cargo install identity.
Go command packages use the same dependency barrier: one explicit or configured
managed `go` request resolves and installs before every `go:` request, and its
exact result is bound into each Go-tool identity.

1. optionally refresh source probes for SDK-installing calls; the `lock`, `outdated`, and `list-remote` resolution-only paths do not execute this flag;
2. find the backend, expand the version alias, and resolve an exact version;
3. if the complete marker exists, run only idempotent `ensure_post_install`;
4. otherwise call the backend's `install`;
5. after all installs finish, generate shims and sort results by backend name.

A bare project `install` that finds a current-platform lock only replays it. If
that section is absent and the command actually resolves project configuration,
it rebuilds the platform tool table from the exact results after the whole batch
and shim generation succeed. Explicit `install TOOL...` remains a one-shot
shared install and writes no project lock. Project `use` publishes `[tools]` and
the corresponding lock upsert as one project-metadata transaction: lock failure
restores configuration, while the already completed immutable shared install is
left available for a retry.

Except for that Node dependency barrier, different tools may run concurrently.
Pipeline or backend locks serialize fixed-backend writes to one `tool@version`
and dynamic writes to one complete install identity. If any member of a batch fails, `try_collect` returns the error
and the final shim-generation phase is not entered. The compatibility isolated
npm path used by explicit `install`/`exec` bypasses the archive CAS pipeline
below and uses a managed npm subprocess with an isolated install root and the
shared osdk-owned npm cache/store. Project-aware and global `use` can instead
select npm or pnpm during planning; see
[npm developer tool implementation](./npm-tools).
Cargo developer tools also bypass the archive CAS pipeline. Their native
lifecycle holds an identity lock across a sibling stage, prefers a controlled
eligible `cargo-binstall`, falls back to `cargo install` only for exit 94, and
atomically publishes validated binaries; see
[Cargo developer tool implementation](./cargo-tools).
Go developer tools reuse that native transaction and invoke one exact managed
`go install` with a staged `GOBIN`; see
[Go developer tool implementation](./go-tools).

## Backend plans

The common contract is [`Backend`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/mod.rs). An archive backend normally calls `ranked_source_list`, then constructs an [`InstallPlan`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs) containing the tool, exact version, candidate URLs, filename, archive kind, optional checksum, strip-root flag, and optional safe subdirectory. [`node.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/node.rs) is a representative implementation.

A request restored from the lockfile first uses [`locked_install_plan`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs), carrying the locked URL, filename, checksum, and subdirectory without querying a release registry again. Built-in archive backends and data-only declarative backends share this path. pnpm's complete JavaScript distribution, Yarn, Deno, Bun, and standalone npm are driven by npm registry packages and SRI. The generic GitHub backend may additionally require Sigstore/Rekor attestation. Rust is the major exception: it delegates toolchain installation to isolated rustup/Cargo homes and lets osdk maintain the completion marker and shims.

## Shared pipeline transaction

[`pipeline::run_with_attestation`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs) performs these steps:

1. Acquire `<tool>/<version>.lock` for a fixed backend. A dynamic backend instead holds an identity-qualified lock through post-processing, `.osdk-install.json` publication, and the completion marker.
2. If `.osdk-complete` exists, the pipeline normally returns early after reverifying any requested attestation and merging evidence. Forced replacement of a fixed archive continues to the next step. Normal CLI install usually short-circuits earlier in `install_one_without_shims` and runs only `ensure_post_install`.
3. Remove a stale install directory that has no completion marker.
4. Check the exact artifact-cache path. An offline miss reports the tool, version,
   filename and how to fetch it online. Partial downloads stay available for resume.
   A filename derived from a URL can contain a signed query or fragment. The
   diagnostic omits those suffixes and escapes control characters. Cache lookups
   and receipts still use the original filename.
5. Download URLs in plan order. A single URL gets up to three transient-error attempts before the pipeline advances to the next source.
6. Verify the supplied or previously persisted checksum, and verify attestation plus its authenticated digest when present. Fail when `require_checksums=true` and neither is available.
7. Extract into a scratch directory under the cache. An optional subdirectory must be relative, contain no `..` or platform prefix, and remain beneath scratch.
8. Ingest files into the BLAKE3 CAS, then materialize the install tree using reflink, hardlink, or copy according to configuration.
   Standalone npm, pnpm, and Yarn generate their launchers under the version lock.
   Yarn uses `bin/yarn.js` or the older `lib/cli.js` and rejects archives missing both.
   Each launcher replaces the directory entry with a private file, leaving
   shared bytes and permissions intact. Only the launcher entries change in
   the new manifest. Generation failure stops publication.
   Bun and Deno use the same lock to add missing Unix permissions. The installer
   checks a private copy against the recorded hash before replacing the command
   and recording its new mode. It never changes permissions on the shared object.
   For GitHub archives with `bin` or `bins`, the installer checks a private
   copy against the manifest before publishing each command. It replaces an
   existing entry only when source and destination paths match. A linked
   `bin` directory or a name collision triggers cleanup of the new install.
9. Write `.osdk-artifact.json`. Fixed tools record a digest of its bytes in the install manifest before writing `.osdk-complete` last.

Before materialization, the pipeline rejects entries at the selected root
that conflict with the receipt, manifest or completion marker. Dynamic
archives also reserve `.osdk-install.json`. Offline installs report a
conflict and keep the archive. Online installs try the remaining sources
in order. Merging verification evidence
checks the previous receipt against its recorded digest and updates only
the receipt and that digest. Other file records stay unchanged.

### Replacing a completed fixed archive

`install --force` scopes replacement to the target install path. The old
directory and its marker stay in place while osdk prepares the candidate.
The new tree sits in a hidden sibling directory with a manifest visible to
GC. The CAS publication lock guards directory moves and rollback.

The version lock covers replacement. Launchers use the final paths. Only
after post-install succeeds does osdk publish the new marker and remove the
backup. On failure it attempts to restore the original directory. The swap
uses multiple renames. A process killed mid-swap can leave the old tree
under `.osdk-reinstall-*/previous` in the tool directory. Rollback excludes
other versions, external files and command side effects.

## Resume and caching

[`pipeline/download.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/download.rs) writes to a sibling `.partial` file and atomically renames it on success. It sends `Range` plus `If-Range` only when partial metadata has an ETag or Last-Modified validator for the same URL. A server that ignores ranges, changes the object, or returns a mismatched `Content-Range` causes a safe restart or failure rather than blind concatenation. Sensitive headers apply only to the initial request and are not retained on cross-host redirects.
This paragraph concerns download headers carried by a generic artifact download
plan. `Source.headers` separately applies to osdk metadata/source probes under an
origin boundary. The managed npm/pnpm delegates currently do not forward
arbitrary `Source.headers`. Project operations may use native trusted
configuration; global npm-tool installs remain anonymous and discard user credentials. Authentication
alone does not block public packages; private/scoped policy still fails closed. See
[npm tools](/en/guide/tools/npm#sources-and-shared-storage).

An artifact-cache hit during an actual pipeline run or reinstall still runs the applicable checksum or attestation verification; mere cache-file existence is not trusted. Offline reinstall can reuse a persisted checksum, but it never falls back to the network when the artifact cache is absent. Ordinary `osdk install` reuses an already complete installation before entering the pipeline and does not revalidate its receipt, checksum, or installed bytes.

Download bars start with a hidden draw target while their style, label, and resume
position are configured, then join the shared `MultiProgress`. These setters can
draw immediately: starting on the default stderr target leaves a zero-progress
line outside the shared area, followed by another line for the actual transfer.
Only the shared area may draw, for known sizes, unknown sizes, and resumed
transfers alike. Regression tests capture a real stderr pseudo-terminal as well
as the shared area, with a standalone bar as a positive control so orphan output
cannot escape observation.

`self upgrade` uses this same downloader, with the download executed by the old
process being replaced. Replacing its executable on disk cannot change that
process's rendering behavior. A CLI regression test upgrades a temporary
installation from a local fixture with a real stderr pseudo-terminal, checking
that no empty progress line escapes, multiple transfer updates are visible,
`--quiet` draws nothing, and both installed programs contain the new bytes.

## Failure semantics and caveats

- An offline extraction failure retains the archive and reports its tool,
  version and filename alongside the underlying error. The pipeline suggests
  fetching another copy only when a source is available and no checksum or
  attestation has already verified the bytes. A failed verification stops
  before extraction and keeps its own diagnostic.
- Each source candidate must complete download, checksum/attestation,
  extraction, and required-directory validation before it is accepted. Failure
  in those stages cleans up that attempt and advances to the next source. CAS
  ingestion, final materialization, and publication happen after a candidate
  has passed content validation; failures in those source-independent stages do
  not retry another source.
- The pipeline removes stale install trees and scratch at the start of the next attempt and removes scratch after successful materialization; failed extraction or materialization may leave scratch temporarily. It keeps `.partial` downloads for validated resume.
- Checksums are policy-dependent unless the backend supplies one, attestation supplies an authenticated digest, or `require_checksums` is enabled. Guarantees therefore differ by backend.
- `ensure_post_install` may have additional side effects. On a fresh Node install, Corepack failure removes the installation tree; on the already-installed fast path, `ensure_post_install` may fail while the existing completion marker remains.
- Delegate backends such as Rust do not traverse the complete archive pipeline; Cargo and Go developer tools also use their own native stage/receipt/seal transaction. Inspect those backends for their exact idempotency and verification boundaries.
- For backends with a generic artifact receipt, a locked artifact URL fixes artifact identity and enables metadata-free reinstall. Reinstallation applies any available or policy-required checksum/attestation checks; with no digest/evidence and `require_checksums=false`, it may proceed without cryptographic integrity verification. npm tools do not use generic artifact receipts. Current schema 4 retains scope, installer, and optional native-lock identity while leaving the dependency-graph payload under installer ownership. Schema 2 graph sidecars remain a compatibility-read path only; see [npm developer tool implementation](./npm-tools). Cargo and Go native metadata likewise describe runtime/source/replay identity rather than a complete graph, so cold offline installation is unsupported; see [Cargo developer tool implementation](./cargo-tools) and [Go developer tool implementation](./go-tools).

Core coverage is in [`pipeline/mod.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs), [`pipeline/download.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/download.rs), [`backend/contract.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/contract.rs), and end-to-end [`isolated_cli.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs).
