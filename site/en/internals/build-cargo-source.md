# Build-time Cargo source selection

This page covers where this repository itself gets crates when it builds and
tests. It is not osdk's Cargo tool backend; that is
[the Cargo developer tool implementation](cargo-tools.md).

## Why the repository no longer pins a mirror

The repository used to point `[source.crates-io]` in `.cargo/config.toml` at a
single mirror. One stalled endpoint then failed every Cargo invocation,
including builds that only needed crates already present in `Cargo.lock`.
Switching to another mirror only moves the same single point of failure.

The root `.cargo/config.toml` now keeps only source-independent settings
(`[net] git-fetch-with-cli`, `[resolver] incompatible-rust-versions`). osdk
selects a mirror at build time, and the selection applies only to the current
command: it is written neither into the repository nor into the user's Cargo
configuration.

## How the source is selected

`scripts/cargo-source.py` does not run its own speed tests or ordering. It does
three things:

1. Take one exact crates.io version from this repository's `Cargo.lock`.
   `anstyle-parse` is preferred because it is tiny, has no build script, and is
   already locked; if it ever leaves, the first checksummed registry package in
   `(name, version)` order is used instead.
2. In a temporary project outside the repository's ancestor tree, declaring only
   the required Rust, run the published
   `osdk --yes --refresh-sources lock cargo:<name>@<version>`. Ranking, probing,
   and archive prechecks are all done by osdk's `cargo:` backend.
3. Read back the schema-4
   `platforms.<platform>.tools."cargo:<name>".native.source` field from that
   temporary `osdk.lock`. It is the field osdk itself uses on replay, so the
   helper never parses human-facing output and cannot disagree with the source
   Cargo actually used.

The selected source must be `sparse+https://` and must not embed credentials,
otherwise the helper fails. The official index
`sparse+https://index.crates.io/` is a valid result: it needs no replacement and
the command runs unchanged.

## Local runs: a temporary `--config`

Local selection also inherits the osdk configuration directory the caller
actually resolves: `OSDK_CONFIG_DIR` when set, otherwise the platform default
(`$XDG_CONFIG_HOME/osdk` or `$HOME/.config/osdk` on Linux,
`$HOME/Library/Application Support/osdk` on macOS, `%APPDATA%\osdk\config` on
Windows). Resolution matches the `directories` crate osdk uses: on Windows it
asks for the Roaming AppData known folder rather than reading the `APPDATA`
variable, because a managed or activated environment can rewrite or clear that
variable and the bootstrap CLI would then use a directory the caller's CLI
never reads; on Unix a missing `HOME` falls back to the passwd entry, as
`directories` does. A source saved by `osdk source pin` without an explicit
directory therefore still wins. CI's `prepare` keeps starting from an empty
configuration so a runner's SDK state cannot leak into the job.

Local tasks use the `run` mode. The helper writes a temporary `config.toml`
containing `[source.crates-io] replace-with` and
`[source.osdk-selected] registry`, then starts the original command with
`cargo --config <temporary file>`. The file disappears with the process;
`~/.cargo/config.toml`, `CARGO_HOME`, and the repository lockfiles are
untouched. Cargo's exit code is propagated unchanged.

Where `--config` goes depends on the subcommand. Built-in subcommands (`build`,
`test`, `check`, `fetch`, ...) accept global options before the subcommand;
external subcommands such as `clippy`, `fmt`, and `nextest` forward trailing
arguments to the inner Cargo invocation, so the option goes after them. Placed
wrongly, Cargo still starts but the inner invocation never sees the selection.

`test-workspace.py`, `windows-wine-tests.sh`, `linux-distro-detection.sh`,
`container-smoke.sh`, and `test-node-migration-rollback.py` start their own Cargo
processes. All of them read `OSDK_CARGO_SOURCE_CONFIG` and pass it explicitly to
the inner commands; the Wine script merges the same block into the config it
copies into its isolated `CARGO_HOME`, replacing a block an earlier `prepare`
wrote instead of appending a second copy. Appending blindly would leave two
`[source.crates-io]` tables in one file, and Cargo rejects the whole config
with a duplicate-key error before starting (measured exit code 101). When
`OSDK_WINE_CARGO_HOME` points at the toolchain's own cargo home, the script
neither copies nor rewrites the user's file and instead puts `--config` on the
command line.

The copy into the isolated `CARGO_HOME` also includes the caller's
`credentials.toml` / `credentials`, with their permissions preserved. Cargo
reads a registry token from that same home, so a config-only copy makes a
credential-authenticated corporate source fail during the dependency download
with `no token found` (measured exit code 101). A reusable target home keeps
files from earlier runs, so the copy mirrors the caller's current set: an
existing file is copied with its permissions and the counterpart the caller no
longer has is removed. Without that, moving the token from `credentials` to
`credentials.toml` leaves the old `credentials` behind; Cargo warns that both
exist, prefers the old file, and keeps sending the stale token (measured 401).
For a shared home the script neither copies nor rewrites anything; the original
files and permissions stay untouched.

`prepare` writes `.osdk-cargo-source.json` into each target `CARGO_HOME`, recording
the index it selected, including the official index. The official index needs no
replacement, so a config block alone cannot tell "prepared with the official
source" apart from "never prepared". `run` reads that record first, then falls
back to the delimited block written by an older `prepare`; only when neither is
present does it probe again. CI therefore selects once, and later tasks and
script subprocesses share that source; the user's own source or registry
configuration is never mistaken for the block.

## CI: prepare once, share afterwards

CI and release builds do not use the local `--config` path. Each Rust job writes
a minimal project that declares only the needed Rust (plus Python 3.12 when a
script needs it), installs the published osdk through the checked-out
`uses: ./`, then runs `python scripts/cargo-source.py prepare` before its first
Cargo download. `prepare` merges the selected source replacement into the job's
managed `CARGO_HOME`; later direct `cargo` calls, task-wrapped scripts, and the
scripts' subprocesses all read that one configuration.

The minimal project lives outside the checkout (`$RUNNER_TEMP` for ordinary
jobs, `/tmp` inside container jobs) so osdk cannot walk up into the repository's
own `osdk.toml`. The published CLI is only a bootstrap tool: the binaries built
and tested always come from the current checkout. The `crates` publish job is
the exception; it always uses the official crates.io index and does not run
source selection, because a mirror can lag behind the just-published osdk-core
that osdk-cli pins with `=version`.

## Native configuration wins

If a Cargo config in the current directory's ancestry, `CARGO_HOME`, or the
user's original `CARGO_HOME` (`OSDK_ORIG_CARGO_HOME`) already names a source,
registry, or credential, or if the environment sets the matching
`CARGO_SOURCE_*`, `CARGO_REGISTRIES_*`, or `CARGO_REGISTRY_*` keys, the helper
does not inject a public mirror and runs the command unchanged. Overlaying a
public mirror on a private registry either breaks the build or sends private
names to the wrong place.

A managed task environment rewrites `CARGO_HOME` to osdk's own directory, which
would otherwise hide the source a contributor set in `~/.cargo/config.toml` or
in an explicit `CARGO_HOME`. The CLI records the caller's value as
`OSDK_ORIG_CARGO_HOME` while building the task environment, with
`OSDK_ORIG_CARGO_HOME_PRESENT` telling "explicitly set" apart from "not set";
an already-activated shell that has this snapshot keeps it. The helper reads it
like this:

- With `OSDK_ORIG_CARGO_HOME_SET`, only the original location is read: the
  explicit path, or the platform default `~/.cargo` (`USERPROFILE` on Windows)
  when the caller never set one. The managed directory belongs to osdk and does
  not represent the user's configuration.
- Without that record, the current `CARGO_HOME` is the caller's effective
  location; CI `prepare` passes the job's `CARGO_HOME` explicitly, so it never
  reads the runner's `~/.cargo`.

On the native branch the helper restores the child's `CARGO_HOME` to the
caller's value (removing it if it was unset), so Cargo and any nested Cargo in
a script read the real configuration and credentials instead of an empty
managed directory. Configs in ancestor directories are independent of
`CARGO_HOME` and need no restoration.

The task environment also puts the osdk shim first on `PATH`, and the shim puts
the managed `CARGO_HOME` back before starting the real Cargo. Restoring the
child's `CARGO_HOME` alone is not enough: the Cargo that actually runs still
reads the managed directory. The helper therefore skips the shim and starts the
toolchain's own Cargo (on Unix the shim is a symlink to `osdk-shim`; on Windows
the shim is an extension-less copy and a real Cargo is `cargo.exe`), then puts
its `bin` first on `PATH`. Both the direct Cargo and any Cargo a script starts
bypass the shim; the managed Rust selection, real exit code, and stdin are
unchanged.

Environment variables are matched by full key, not a broad prefix:
`CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse` only names an index protocol and
does not mean the user already chose a source, so it must not silently disable
selection. A credentials file counts only when a `[registries.*]` or
`[registry]` section is present alongside it.

## Fail closed

When every source fails, the lockfile has no `source`, the schema is wrong, or
the platform entry is ambiguous, the helper exits non-zero and Cargo never
starts. A caller never gets a false success where the command ran against the
default source.

## Verification

`scripts/test-cargo-source.py` covers lockfile parsing, native-configuration
detection, config merging, process wiring, and the `run` mode reusing a
`prepare` result instead of selecting a second time. The native-branch cases
also assert that the selector was not called and that the child received the
caller's original `CARGO_HOME`; one of them runs a real Cargo
`config get --show-origin` to prove the final read is the original
configuration. The real `osdk run` entry cases use the CLI and shim built from
the reviewed commit and cover the default HOME, an explicit `CARGO_HOME`, an
activated-shell snapshot, and a prepared job home; both the direct task and a
script's own Cargo assert that the caller's source is what Cargo reads. Calling
the shim directly fails because it replaces `CARGO_HOME` and reports `source`
unset, which proves those cases really pass through the shim. Another group
places a token-authenticated corporate source and its `credentials.toml` in the
caller's home for the same four environments, then runs a direct task and a
script's own Cargo through the real `osdk run` against a loopback
`auth-required` registry: it asserts the token reaches the index and archive
requests, the original file hashes stay unchanged, and the managed home holds no
credentials (the prepared environment instead uses a credential-free mirror, so
its managed source differs from the corporate one). Calling the shim directly
fails the same fetch with 401 because its managed home has the source but no
token, which is that group's red control. The default-configuration cases
actually run `osdk source pin` and read it back with the same real CLI; Linux
asserts the XDG directory and macOS asserts `~/Library/Application Support/osdk`,
and each treats the isolated empty directory as a red control where both
`[pinned]` and the custom source disappear. The Windows known-folder mapping is
covered by read-only cases; the case that writes the default config only runs
in a disposable identity. The named `osdk run cargo-source-windows-config`
task supplies the write opt-in, then its strict entry checks that the host is
Windows, `OSDK_CONFIG_DIR` is not overridden, and the target is disposable.
Under Wine the resolved directory must map inside `WINEPREFIX`; a native CI
runner is identified by `GITHUB_ACTIONS` plus `RUNNER_TEMP`. A missing
condition, skipped test, or zero-test run exits nonzero with an executable
instruction, so an ordinary checkout never rewrites the daily config. The case
drives the real `_bootstrap_env`, asserts HOME/XDG are isolated, and finds both
the pin and the custom source. The Windows CI job clears the Action-exported
`OSDK_CONFIG_DIR` only at its disposable runner boundary and then calls the
same named task; the ordinary `cargo-source-check` may still skip by platform
and never writes a user's config. The Wine isolated-`CARGO_HOME` case has a real Cargo parse the
merged file; replacing the merge with a blind append puts a duplicate key in
one file and Cargo exits 101, which is that case's red control. The credential
cases start a loopback HTTPS sparse registry with `auth-required=true` and place
the config plus `credentials.toml` in the default HOME location and in an
explicit `CARGO_HOME`, one at a time; each run goes through the helper's native
branch, the Wine home preparation, and a real Cargo download. They assert the
index and archive requests carry the token, the original file hashes are
unchanged, and the copied credentials keep mode 600. Removing the credential
copy makes both downloads fail with 101 (`no token found`), which is the case's
red control. A reuse case runs the same target home through the migration and
rotation: old `credentials` -> `credentials.toml` with a new token, the same
file rotated again, a move back, and the caller deleting every credential. Each
phase clears the target's download cache and fetches for real, asserting the
index and archive requests carry only the current token; after the deletion the
fetch fails and the old token is never sent. Leaving a stale copy behind makes
the same assertion fail. Selection is
mocked there:
the tests prove the helper's behavior, not that any live mirror is reachable.
Live selection evidence comes from actually running `osdk lock`, and the two are
recorded separately. `osdk run cargo-source-check` is the task-list name for
this test suite. The three-platform GitHub CI test job runs the same command
after `test`, so the local and remote gates check the same set; the script exits
non-zero when `unittest` ran zero cases, so a renamed or undiscovered class
cannot turn the gate into a green empty run.

In CI the MSRV job resolves Cargo inside its minimal tool project before the
cache step. It checks the sibling compiler version, exports the toolchain bin
directory and passes the concrete executable via `--cargo`. This keeps the
checkout’s newer Rust selection out of the bootstrap shim lookup.

The local MSRV task separately passes `--rust-toolchain 1.91.1`. The helper runs
`rustup which --toolchain 1.91.1 cargo` to obtain the concrete Cargo, then puts
its `bin` first on `PATH`, fixing both Cargo and its sibling rustc to the minimum
version. Merely wrapping the Python helper in `rustup run 1.91.1` cannot constrain
the Cargo that Python later finds on `PATH`. The regression puts the wrong
version first and asserts that the resolved Cargo starts while the child's first
rustc comes from the same directory.
