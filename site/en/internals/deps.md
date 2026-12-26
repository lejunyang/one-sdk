# Application Dependency Implementation

This page covers how `osdk deps` is put together and why a few of its choices are
what they are. For usage, see [application dependencies](../guide/project/deps).

## Why a separate subsystem

osdk only ever had one semantic: install *a tool*. That holds even where it goes
deepest -- the `npm:<pkg>` backend installs a tool's own full dependency tree,
while the project-level orchestration in `npm_tools.rs` adds *one* package to
`package.json` and installs it. The granularity is **per dependency**, not "read
a whole manifest and materialize an application environment once".

`deps` supplies that second thing. It does not redo what package managers already
do well (resolution, download, writing a lockfile). It takes over only the
decisions osdk is better placed to own: which installer, whether a frozen install
is possible, registry policy, reading the result back, recording the identity in
the lock.

## Module layout

```
crates/osdk-core/src/deps/
├── mod.rs      common layer: provider table, discover, select_installer, plan
├── node.rs     the four Node providers, command construction, yarn line split
└── state.rs    freshness state and decisions
crates/osdk-cli/src/deps_cmd.rs   CLI orchestration and reporting
```

The whole `deps` module sits behind the `install` feature (`lib.rs` has
`#[cfg(feature = "install")] pub mod deps;`). The shim never materializes a
dependency closure, so none of this code is in its build. Measured: the shim grew
by 0.05%, which is noise.

For the same reason `deps` **adds no method to the `Backend` trait**.
`Registry::new()` instantiates every backend as `Arc<dyn Backend>`, so each trait
method enters a vtable the linker cannot prove unreachable -- that once cost the
shim 5.15 MB. Real binary paths come from the existing `Backend::bin_paths`.

## Why not through the shim

`deps` runs the package manager version selected for dependency installation.
A newly installed version may have no project declaration yet, and an unselected
shim can try the [original PATH](../guide/config/tool-selection#unselected-shims).
`deps` resolves the selected executable via `Backend::bin_paths` and prepends
the corresponding Node bin directory to the child PATH so dependency scripts
can call `node` directly.

## osdk owns the frozen decision

This is the subsystem's most consequential design choice, and it comes from
measuring all four installers (versions below):

| installer | "frozen" command with no lockfile |
| --- | --- |
| npm 10.9.8 | exit=1, `EUSAGE` |
| pnpm 12.5.1 | exit=1, `ERR_PNPM_NO_LOCKFILE` |
| yarn berry 4.6.0 | exit=1, `YN0028` |
| **yarn classic 1.22.19** | **exit=0, installs anyway, writes no lock** |
| **bun 1.4.2** | **exit=0, installs anyway, writes no lock** |

The last two rows are the whole reason: delegating the frozen decision would be
**silently wrong** on two of four -- the command succeeds, there is no warning,
it simply did not freeze. And `yarn@1` additionally accepts berry's `--immutable`
while neither freezing nor blocking scripts, the worst failure shape of the set
because it looks like it worked.

So osdk checks for the lockfile itself and picks the arguments from that, and
when it has to fall back it **says so** instead of downgrading silently.
`--frozen` turns that fallback into an error.

## yarn must be dispatched on its major

Classic and berry differ on both flags that matter, and not merely by name: one
silently accepts the other's flag and ignores it.

| | freeze | block scripts |
| --- | --- | --- |
| classic 1.x | `--frozen-lockfile` | `--ignore-scripts` |
| berry 2+ | `--immutable` | `YARN_ENABLE_SCRIPTS=false` |

Berry 4.6.0 **rejects** `--ignore-scripts` with
`Unknown Syntax Error: Unsupported option name` (its `install` accepts only
`--json`, `--immutable`, `--immutable-cache`, `--refresh-lockfile`,
`--check-cache`, `--check-resolutions`, `--inline-builds`, `--mode`), so blocking
scripts there has to go through the environment.

The version comes from the `packageManager` field. When it is absent, berry is
assumed -- berry **fails loudly** without a lockfile while classic continues
silently, so the cost of guessing wrong is asymmetric.

One related measurement: pnpm 12.5.1 and bun already block dependency build
scripts by default (which is why pnpm 12 reports `ERR_PNPM_IGNORED_BUILDS` and
suggests `pnpm approve-builds`). osdk still passes `--ignore-scripts` explicitly
rather than relying on one version's default.

## Listing is tiered; operand-free batch materialization is not

`--list` shows the current config root; `--all` expands `[deps].roots`. The asymmetry
is deliberate, and it cannot be reversed.

Listing is a **readability** problem: in a repository with dozens of packages, the
full set scrolls "what is the state of the layer I am in" off the screen. mise makes
the same trade with `mise tasks` versus `mise tasks --all` (the former covers the
current config_root and its parents only), which is worth noting as corroboration.

Materializing is a **correctness** problem, but two invocations must stay distinct.
An operand-free `osdk deps` is a batch operation and still covers every declared
root. An invocation with a bare provider name is targeted and may select only the
project root nearest the working directory; otherwise `osdk deps uv` crosses into
every same-named sub-project. Full addresses are exact: `//:uv` is the config root
and `//apps/api:uv` is the declared sub-project.

Accordingly, `wants_rooted` expands only for an operand-free batch run, `--all`,
`--filter`, or a rooted id with a non-empty path. Tests count `would run in` plans
and assert cwd rather than merely reading labels: a bare name from the root, a bare
name from a child, `//:provider`, and `//path:provider` must each produce exactly one
RunPlan.

One more thing the test recorded: `--dry-run` prints the **directory path**, not the
rooted id, so proving "materializing covered the sub-projects" means matching paths
and counting `would run in` occurrences. The first version matched
`//apps/api:npm` and failed for a reason unrelated to the property under test --
output format, not coverage.

The tiering has one side effect worth stating plainly: **a plain `--list` no longer
expands roots, so a broken manifest in a sub-project goes unnoticed during a bare
listing**. Fail-closed itself did not loosen -- materializing, `--list --all`, and
naming a rooted id all still error out on it. But "just list it and see" no longer
doubles as a whole-repository check; ask for `--all` when that is what you want. An
existing test caught this during wiring:
`a_broken_manifest_inside_a_root_fails_closed` reaches the broken sibling only
through `--list`, so it now has to request expansion explicitly.

## Monorepo roots: matched segment by segment, not scan-then-filter

`discover_in_roots` descends one pattern segment at a time: a literal segment is a
`join`, and only a wildcard segment causes a `read_dir` of **that one level**. The
results may coincide with "walk the subtree, then filter by pattern", but the
properties do not: the latter has to read every directory to decide, and one
missing filter condition turns it silently into a whole-repository crawl.
Descending by segment makes "only look where it was declared" structural, rather
than dependent on a filter branch always being right.

`**` is not supported. It would turn a declared root back into an arbitrary
subtree walk, which is the thing this feature exists to prevent, so it is absent
rather than present-and-restricted. Write the depth out (`apps/*/*`).

`glob_matches` refuses any name containing a separator. Every current caller
passes a single directory name, so this changes nothing today -- but a matcher that
*can* span a separator means the next caller to pass a multi-segment string
silently gets the subtree crawl. That guarantee belongs in the function, not in
every caller remembering.

### An "injection that stayed green", and what it improved

The first injection against the core invariant **did not fail**. Two reasons, both
worth recording:

1. My initial injection routed literal segments through the wildcard branch. That
   is **not a defect**: `glob_matches("apps", name)` still accepts only `apps`, so
   the change merely reads a directory to confirm what `join` already knew.
2. The load-bearing branch is the `glob_matches` call. But replacing *that* with
   `true` stayed green too, because every fixture used `apps/*`, whose only
   wildcard segment is a bare `*` -- which **should** match every directory. So
   "accept any name" and "match the pattern" produced identical results, and the
   filter was never actually under test.

A test using `api-*` was added (`api-v1`/`api-v2` must match, the adjacent
`web-v1` must not), and replacing `glob_matches` with `true` now turns it red.
This is a concrete instance of AGENTS.md's "the probe must fall inside the
mechanism under test": **a fixture that only ever uses a bare `*` cannot test a
wildcard filter.**

## Custom providers: three fields became Cow, not everything became String

A custom provider's name comes from config, so it is a runtime `String`, while the
built-in table is static `&'static str`. Widening everything to `String` would make
every built-in entry allocate, across a 40-site diff.

Only three fields actually carry a provider name: `DetectedProject::provider`,
`InstallerChoice::provider` and `RunPlan::tool`. Those three became
`Cow<'static, str>` -- `Borrowed` and allocation-free on the built-in path, `Owned`
for a custom one. The static schema tables are untouched.

`Resolved::schema` became an `Option` accordingly. Not to dodge the type system:
**not having a built-in schema is precisely what makes a provider custom**, so
`Option` states the fact more directly than a sentinel or an error would. A custom
provider's `sources`/`outputs` therefore come straight from what was declared --
there are no defaults to fall back to. Declaring none means freshness cannot be
established, so it runs every time; not "always fresh", which would be the
vacuous-truth trap.

A custom provider's `outputs` are treated as **required**: writing them down is a
claim that the step produces them, so their absence means the step did not deliver
what it promised. Built-in providers keep their own mix of required and
optional-once-seen.

## `run` does not go through a shell

The command is split on whitespace and executed directly. Handing it to `cmd.exe`
or `sh` would make one `run` line mean different things on different machines --
and this string is committed -- while quoting rules would become a portability
hazard. Anything needing shell features belongs in a script that `run` invokes.

Program resolution takes a different path for a custom provider: it brings no tools
of its own, so there are no install directories to search. The name goes to the OS
for a PATH lookup, and the PATH the child receives is "resolved tools first, then
the inherited one", so whatever `depends` installed is found.

## A custom `run` goes through the package-source adapter too

The package-source adapter, `package_sources::apply`, decides from **the program
and that command's own arguments**; exec and the shims call the same entry point.
It has no need to know whether a plan is built-in or custom, so deps should not
make that distinction for it. Both call sites used to sit inside
`config.run.is_none()`, and the consequence was that
`[deps.pnpm] run = "pnpm install --filter app"`, written only to add a `--filter`,
silently lost `[registries.npm]` and `[settings.precedence] npm = "osdk"`.
`osdk registry test pnpm` showed the configured registry as selected, while the
pnpm that `osdk deps` actually started still read the mirror from the machine's
`.npmrc`. Nothing reported an error; it surfaced only as an install failure when
that mirror was missing a version.

Removing the condition changes no rule. Every exception comes from the adapter's
existing rules:

- registry arguments, and arguments selecting another directory or native
  configuration, pass through;
- `deps.env` was already part of the plan's `env`, so together with the process
  environment it forms the "explicit source variables", and a hit passes through;
- a program the adapter does not recognise as a package manager returns
  `native command; no package-source adapter` with the environment untouched, so
  `run = "make deps"` behaves exactly as before.

Freshness needs no special case. The registry injected while planning is written
into the plan's `env`, and `freshness_command` hashes the whole plan. After the
run and before recording, `env` is restored to the planning-time copy, so the
decision and the record use the same material: a custom `run` becomes fresh after
it succeeds, and stale again when the selection changes.

Execution decides once more (planning runs offline without probes, so `urls`
candidates can only be chosen here), but it starts from `Resolved::declared_env`,
the plan's environment from **before** source injection, not from the copy
planning already injected into. Otherwise the adapter read osdk's own
`pnpm_config_registry` as an explicit source variable: the outcome was unchanged
(pass through, keeping the planning value), but `--explain` printed a second line
claiming `native environment pnpm_config_registry has invocation priority`,
contradicting the `selected` line above it. Planning only injects from a `default`,
which needs no probe, so deciding again from the declared environment yields the
same value.

The adapter and the freshness inventory (`native_files`, `invocation_files`) must
pick native files by the same program name, so they share `adapter_program`: the
file name (either `/` or `\` as separator) without `.exe` / `.cmd`. Built-in plans
already use bare names, so the difference only showed on a custom `run`:
`run = "uv.exe sync"` was adapted as uv and got its index injected, while freshness
hashed npm's native files, so an edited `uv.toml` still looked fresh.

## depends decides order, and a cycle is an error

`order_by_depends` topologically sorts. A cycle is refused rather than resolved
arbitrarily: choosing an order would run a step before its input existed, and the
failure would name the wrong provider. Dependencies pointing at providers that are
not configured are ignored -- that is a no-op rather than a contradiction, since a
disabled provider has nothing to wait for.

## One "injection that stayed green" exposed a code problem, not a test problem

`plan_custom` originally had two guards: `command.is_empty()`, and then
`parts.next()` returning `None`. Injecting a fault into either produced **no
observable change**, because the other still rejected.

That is not a weak test -- it means **a guard whose removal is invisible cannot be
trusted to be there**. It was collapsed into a single check, and the injection was
then confirmed to turn it red.

In the same spirit, `plan`'s ecosystem dispatch lost its catch-all arm: every
ecosystem now has an implementation, so adding one should fail **at compile time**
rather than print "not implemented yet" at runtime.

## go / cargo / deno: why there is no script-suppressing flag

Node and Python both need build scripts explicitly turned off. These three do not
-- not as an omission, but because **the fetch step has no such hook**. Measured
(go 1.27.1 / cargo 1.98.0 / deno 2.9.6):

- After `cargo fetch`, `target/` **does not exist**, so `build.rs` never ran; build
  scripts are a `cargo build` concern.
- `go mod download` leaves no artifact in the project.
- `deno install` creates no `node_modules`.

So adding an `--ignore-scripts`-style argument "for symmetry with npm" would either
be rejected by the tool or silently do nothing -- both worse than not passing it.
The `no_script_suppressing_flag_is_invented` test guards exactly that.

All three have a **real** frozen mode, in contrast with the Node round (yarn classic
and bun exit 0 and install anyway with no lock). And **cargo's `--locked` is the
strictest freeze in this subsystem**: it exits 101 even when the lock is merely
stale, where `uv sync --frozen` quietly installs the old set. That makes
"`--locked` means the same thing across ecosystems" a wrong assumption -- each one
has to be measured separately.

### GOTOOLCHAIN and UV_PYTHON_DOWNLOADS are the same problem

`GOTOOLCHAIN` defaults to `auto`: when `go.mod` asks for a newer Go, go goes and
fetches a different toolchain (measured: `go: downloading go1.99.0`; it failed here
only because that version does not exist, but **the attempt itself happened**). The
fetch would then run under a Go that osdk neither selected nor verified -- exactly
isomorphic to uv downloading an interpreter. Both are pinned explicitly:
`GOTOOLCHAIN=local` and `UV_PYTHON_DOWNLOADS=never`.

`CARGO_HOME` needs no new convention: `backend/rust.rs:39-40` already points it at
`<data>/cargo`, so deps inherits that and does not mix with the user's own
`~/.cargo`.

### One test that was discarded

The first version asserted "a `go.mod` is not parsed as a Node manifest". It could
**never fail** -- `node::declared_manager` returns early when the ecosystem is not
Node, so a misrouted `go.mod` was harmless. That is a probe outside the mechanism it
claimed to cover: injecting the catch-all dispatch left it green.

It was replaced with "these manifests are validated, and a broken one is not
skipped", and that one was confirmed to fail when validation is removed. The
dispatch was still made **exhaustive, with no `_` arm**: having the compiler demand
an arm is cheaper than learning about a missed wiring from a user.

### bundler / composer being unsupported is a hard constraint, not a preference

`backend/registry.rs:21-36` has no ruby and no php, so D2's "install the missing
package manager" chain cannot work for those ecosystems. Listing a provider whose
precondition osdk cannot meet would give the user "declared, detected, failed while
installing the tool" -- worse than saying plainly that it is unsupported. Support
requires adding the language backend first, which is a separate piece of work.

## Deep verification: predicates chosen by measurement, not by plausibility

The design originally proposed L2 as "`pyvenv.cfg` creator/interpreter still the
recorded one" plus "key package metadata present". Each candidate was tested
against real tampering before any of it was implemented, and both of those were
**dropped**:

| Tampering | pyvenv.cfg | dist-info present | **per-file RECORD** |
| --- | --- | --- | --- |
| delete a file inside a package | missed | missed | **found** |
| change a file's contents | missed | missed | **found** |

The reason is plain: they describe **how the environment was created**, while
tampering changes **what is in it**. That is exactly AGENTS.md's "assertion
detached from the mechanism under test" -- keeping them would let `--verify` pass
an environment that is already broken, which is worse than having no layer at all.

What survived is the receipt each package manager writes **itself**: Python's
`dist-info/RECORD` (measured: 14 of idna 3.10's 15 lines carry size and sha256),
npm's `node_modules/.package-lock.json` (per-package version and integrity), and
pnpm's store index (per-file size and sha512 -- see below). osdk reads those
instead of keeping a second dependency graph -- the same judgement as "the native
lock is the source of truth".

Size is compared rather than sha256 because it catches the same class of tampering
(measured: appending one line took 13239 to 13251) at a fraction of the cost, and
a verification too slow to be run protects nothing. The hash is still in RECORD if
a `--verify --deep` ever needs it.

### What the reverse control exposed

"A clean environment must pass everything" **failed** the first time: a freshly
created venv still reported one size mismatch. The cause was not a false positive
in the predicate -- it was that **`uv` had written the tampered file into its
global cache**, so every new venv copied the bad version from there. A fresh
`UV_CACHE_DIR` brought it to zero.

Two consequences. Methodologically this is AGENTS.md's "reused polluted state"
family: had "even a clean environment reports an error" been read as an unreliable
predicate, L2 would have been abandoned on exactly inverted evidence. And as
product behaviour, it means **`uv pip sync` does not verify the contents of
already-installed files** (measured: the modified `core.py` still carried its edit
after a sync), so "just run it again" is not a fix. That is why a `--verify`
failure recommends clearing the cache and reinstalling.

### pnpm: the receipt is in the store, and its address comes from the lock

`node_modules/.modules.yaml` supplies `storeDir`. osdk reads it with a YAML
parser, which also accepts the JSON object written by pnpm 10. The manifest's
`storeDir` text is used as the index path prefix; the suffix is joined with the
host's `Path`, so a cross-platform read can mix `/` and `\` and the result is
not necessarily a host-native absolute path. The store's JSON indexes hold file
sizes and SHA-512 digests. The package ID and tarball integrity in
`pnpm-lock.yaml` determine the index address.

- pnpm 9 uses v3 at `files/<first two hex digits>/<rest of digest>-index.json`.
- pnpm 10 uses v10 at `index/<first two hex digits>/<next 62 digits>-<package ID>.json`.
  Registry package IDs use `name@version`. pnpm replaces path-special characters
  such as `/` with `+` in the filename.

Both layouts derive the address by decoding the tarball's base64 SHA-512 digest
to hex. Each file record in the index must have a valid SHA-512 digest. If an
index is missing or cannot be read or decoded, L2 reports the full path, store
version, and reason. It still checks other packages and includes their file
counts. A same-length edit reports the actual and recorded SHA-512.

Dispatch order is load-bearing too: look for `.pnpm` first, fall back to npm. An
npm install followed by a pnpm one leaves the old `.package-lock.json` in place, and
reading it would verify a tree that is **no longer the one installed** -- silently.

yarn stays unsupported: Berry's PnP keeps dependencies in a single zip-backed store
with no per-package tree to compare against. Adding a predicate that would pass
whatever the environment looked like is worse than admitting the gap -- the same
reasoning that retired the `pyvenv.cfg` candidates at the top of this section.

### "Could not check" is not "checked and fine"

With no receipt to read, L2 reports `ReceiptMissing` rather than returning an
empty clean report. `checked == 0` with no findings would be a vacuous pass,
dressing up "nothing was examined" as "nothing is wrong". The report therefore
states how many entries were checked.

`--verify` short-circuits before anything is installed: it is a check, not a
command that changes the environment.

## Python: two asymmetries with Node

Both measured on 2026-09-22 (uv 0.12.17 / CPython 3.12.14), by the same judgement
as the Node round: an sdist-only package whose `setup.py` writes a marker file, so
"did a source build happen" is answered by the marker, not by the exit code.

**One: denying source builds requires a flag, not an environment variable.**
`UV_NO_BUILD=1` is **silently ignored** by `uv pip install` (exit 0, marker
present, the source built anyway); only `uv sync` honours it. In
`uv pip install --help`, `--no-build` carries no `[env:]` annotation while
`--no-build-isolation` on the same page does -- the same variable name behaves
differently across subcommands.

This is the **exact inverse** of yarn, where berry rejects `--ignore-scripts` and
only `YARN_ENABLE_SCRIPTS=false` works. So the Node lesson that "env is an
equivalent channel" does **not** carry over. Deriving it by symmetry would have
produced a switch that looks enabled while every sdist keeps building locally.

**Two: `--frozen` does not mean "the lock is current".** With a lock that
disagrees with `pyproject.toml`, `uv sync --frozen` still exits 0 and installs the
old set, the newly added dependency missing, because its only promise is not to
update the lock. Checking consistency is `--locked`. `npm ci` fails in that same
situation, so osdk passes both flags to uv.

**Three: top-level requirements must not be handed to `pip sync`.** Measured with
a file containing only `aiohttp==3.14.3`, `uv pip sync` installs aiohttp without
multidict/yarl; rerunning it over a complete environment actively removes those
transitive dependencies. `==` pins a root version but does not prove the file
contains the complete closure. `pip-requirements` therefore uses
`uv pip install -r`, preserving dependency resolution. The tradeoff is deliberate:
it does not prune extra packages and never claims to be frozen. Strict reproduction
uses the `uv` provider with `uv.lock`.

## The prelude, and why a "before" step exists

`uv sync` creates the project environment itself; `uv pip install` needs an
existing target environment to put dependencies in the project's `.venv`.
Papering over that asymmetry with an
implicit `uv venv` inside the runner would hide it from `--dry-run` and from the
freshness hash.

So `RunPlan` carries `prelude: Vec<Vec<String>>`: same program, same cwd, same
env, run first and in order. It appears in the printed command string and
therefore in the hash -- otherwise "create the environment, then install" and
"install into whatever is already there" would hash identically.

The prelude has to be **idempotent**: plain `uv venv` exits 2 (`Failed to create
virtual environment`) once one exists, so every run after the first would fail
before reaching the install. `--allow-existing` reuses it instead of rebuilding
and discarding the cache on every run.

## `[deps.<p>].dir` was declared but did nothing

`dir` had been in the schema and the docs all along, but the providers used
`project.root` directly and the setting was ignored entirely. **A declared setting
that does nothing is worse than an absent one**: the project looks configured while
the command runs somewhere else.

Both providers now share `effective_cwd`, and `dir` is read **accepting either
separator** -- it comes from a committed `osdk.toml`, the machine that wrote it is
not necessarily the one reading it, and `Path::components()` only understands the
host's own separator. Its test exercises both spellings on every platform, with no
`#[cfg(windows)]`: adding one would declare that the other half is never verified,
which is exactly where this class of bug hides.

## Acquiring tools is delegated

When a package manager is missing, `deps` calls `install_one_without_shims` --
the same path `osdk install` uses. The reason not to build a second one is
concrete: that path already carries source selection, verification, attestation
and the CAS, so an independent implementation would have to duplicate all of it
to be equally trustworthy, and the duplicate is the copy that rots.

Versions come from different places per role. An installer's version can be
pinned by the manifest's `packageManager` field; a runtime's cannot, so it comes
from `[tools]`, falling back to whatever is already installed.

`--no-install-tools` draws its line at **acquiring**, not **using**: a tool the
user installed works as normal, a missing one is an error naming the command that
fixes it. CI needs that distinction -- tools should come from an explicit, reviewed
`osdk install` rather than whatever a given run happened to fetch.

## PATH is prepended, not appended

`run_plan` puts the resolved bin directories at the *front* of PATH. This is not
a style choice: npm and pnpm are themselves node scripts, and dependency
lifecycle hooks invoke `node` directly, so an unrelated node earlier on PATH would
win and the install would run under a runtime osdk did not select -- while looking
entirely normal.

Program lookup searches the installer's own directories first and then all of
them. The second pass is required because npm ships with node and lives in
node's bin directory rather than its own.

`RunPlan` separately carries a platform-neutral canonical program name. Execution
still searches candidates such as `bun.exe` / `bun` and `cargo.exe` / `cargo`, but
diagnostics, freshness hashes and the `run` field in `osdk.lock` use only canonical
names such as `bun` and `cargo`. Otherwise candidate ordering can make even a lock
generated on macOS contain `.exe` and create meaningless cross-platform diffs.

## Recording happens only after success

`record` runs only after the command returns successfully, and that ordering is
load-bearing. Moving it ahead of the run would not break the current run -- that
one still fails loudly -- but the *next* one would report "up to date" for a tree
that was never populated, converting one visible failure into a silently broken
working tree.

The lock's `native_lock` section digests the file as it exists **after** the
install, so it describes what was actually consumed rather than what was intended.
On a first install no lockfile exists yet, so the section is absent; the next run
adds it, which is also the run where the command changes from `npm install` to
`npm ci`.

## Discovery is fail-closed

`discover()` walks upward from the current directory, nearest wins, and **does
not recurse downward** -- a blind subtree scan would drag unrelated packages in
from a monorepo.

A manifest that exists but is not a regular file, or will not parse, is an error
rather than a skip. Walking silently past a broken `package.json` produces
"installed the wrong project, or nothing, and reported success".

`select_installer()` keeps the priority order `npm_tools.rs` already established
in `select_automatic_installer`: declaration → existing lock → the sole eligible provider. Both contradictions (a declaration disagreeing with the lockfile's owner,
two lockfiles of one ecosystem) name the specific files and then refuse.

`catalog::owned_in` takes the providers of the native workspaces a directory is a
member of. Before ownership is decided, a member's lockfile of a different
installer in that workspace's ecosystem is taken off its `DetectedProject` and
recorded as an `IgnoredLock`; the CLI prints it as a `note:` under `--explain`.
The exemption is scoped to members because only there does a single installation
run elsewhere (at the workspace root) and never read the file: a workspace root
is not its own member, so two lockfiles there still conflict, and a lockfile of
the workspace's own installer inside a member still fails as an independent
lockfile.

The same membership breaks a tie: when a member has no declaration and no
remaining lockfile, and several enabled providers match its manifest, the
workspace's installer is chosen. This changes no outcome that used to work. A
shared workspace already requires every member to be owned by its installer
(the member-count check in `catalog`, and for pnpm the explicit
"conflicting package manager" check), so the only alternative was an
"ambiguous providers" error the user could not resolve through configuration.

## Trust, in three tiers

This follows the philosophy `trust.rs` states about itself: a dependency
declaration cannot execute anything the publisher did not ship as plain files, so
the declaration must not be gated -- "re-approving for every added package
teaches the user nothing".

| Case | Approval | Why |
| --- | --- | --- |
| `[deps.pnpm]`, `sources`, `outputs`, `auto`, `dir`, `depends` | No | Scripts are off by default; this only declares what to install |
| `registries` | Yes, `WeakensVerification` | The source of the bytes changed -- **not** code execution |
| `env` variables named `*_REGISTRY`, `*REGISTRY_SERVER`, `*_INDEX_URL`, `*_DEFAULT_INDEX`, or containing `:REGISTRY` | Yes, `WeakensVerification` | Equivalent to the row above; cannot be left out |
| `allow_build_from_source` | Yes, `ExecutesCode` | Arbitrary code really does run locally |
| A custom provider's `run` | Yes, `ExecutesCode` | Arbitrary command, and `auto` can trigger it |

The third row closes a **real hole** found during implementation: the first draft
inspected only a provider's direct keys, so `index` demanded approval while
`env = { NPM_CONFIG_REGISTRY = "…" }` achieved the same redirect for free. A gate
one spelling walks around is not a gate.

The match is by **suffix**, not prefix. AGENTS.md records what a too-wide prefix
costs (`UV_INDEX_` sweeps in `index_strategy`, `NPM_CONFIG_FUND`, and other
unrelated settings), and the damage in that direction is **invisible** -- a
needless approval prompt, or a feature quietly switched off. So both directions
are tested: names that should match, and names that should not.

A `deps` trust requirement **must not affect tool dispatch**. In
`affects_tool_dispatch`, `deps` returns `false` alongside `sys`, `task`, and
`models`. Otherwise a project that merely declares a provider
could not run `cargo --version` -- exactly the `[sys.pkg]` accident.

## Cargo workspace lock ownership

For a built-in Cargo project, planning runs
`cargo metadata --no-deps --format-version 1 --offline` from the same directory
as the fetch, using Cargo directly from the installed or linked toolchain.
osdk takes Cargo's configuration variables from the merged fetch environment.
An empty `CARGO_HOME` falls back to `.cargo` under the effective `HOME`
(`USERPROFILE` on Windows). osdk follows Cargo's case-sensitive lookup for
`CARGO_RESOLVER_LOCKFILE_PATH` in the fetch environment.

Cargo reports the workspace root and member manifests. osdk compares canonical
paths to confirm membership. The default lock is `Cargo.lock` at the workspace
root. A standalone crate is its own workspace root.
The plan keeps the member's
working directory and `osdk.lock` ownership. The workspace root does not need a
separate osdk deps declaration. If the native query fails, the frozen diagnostic
reports the failure. If Cargo is unavailable, a local lock gives a provisional
locked plan. Actual execution prepares Rust under the install lock and recomputes
the plan with the prepared Cargo before fetching. A provisional plan cannot use
cached freshness. Without Cargo or a local lock, a member's frozen plan requires
installing or linking Rust first.
Previews query Cargo only in the toolchain directory. If execution resolves
Cargo to the rustup proxy in the shared bin directory, replanning and fetch
use the same executable and pass the selected toolchain name through
`RUSTUP_TOOLCHAIN`. The read-only query disables rustup auto-install,
as does fetch with `--no-install-tools`. If the proxy cannot answer the
query, a project with a detected local lock still runs `cargo fetch --locked`
and bypasses the freshness cache.

osdk resolves the lock path using Cargo's configuration precedence, including
ancestor and included files and `CARGO_HOME`. In Cargo 1.97 and later,
`resolver.lockfile-path` or `CARGO_RESOLVER_LOCKFILE_PATH` can explicitly put
the workspace lock in another location, including a member directory. The
configured filename must be `Cargo.lock`. Cargo opens it in the configured path's
parent directory, so a trailing separator still tracks the same lock.
The effective lock, Cargo configuration,
root manifest and member manifests feed the plan, the check under the install
lock and the success record. If metadata lists a local dependency outside the
workspace, or an override may introduce local dependencies the query cannot
see, osdk runs `fetch --locked` to let Cargo validate the lock. Once Cargo confirms
the workspace, an explicit `--frozen` also runs `fetch --locked` without using a
cached result if osdk cannot establish the effective lock path.
A standalone crate with a local lock also keeps `--locked` for plain `deps`
in that case, so Cargo can validate the lock.
`sources = []` disables freshness for Cargo.

## npm workspace lock ownership

When an npm member has no npm lock of its own, native npm uses the root
lock of the nearest ancestor that lists it under `workspaces`. osdk resolves that
chain statically at planning time: it walks up from the member directory, stops at
the directory holding the configured `osdk.toml`, and stops at the first ancestor
that declares the member. `workspaces` may be a bare array or `{ "packages":
[...] }`. npm first folds the pattern strings, in declared order, into a final
include set and exclude set, then expands the includes: an entry with an odd
number of leading `!` joins the exclude set, and a later include revokes an
earlier exclusion only when the include *string* matches that exclusion glob;
otherwise the exclusion stays. In `['packages/*', '!packages/b', 'packages/?']`
the `b` directory therefore remains excluded, because `packages/?` and
`packages/b` are different strings and the later include does not re-add it.
Directory matching reuses the pnpm/uv `matcher` / `expand` / `check_boundary`
helpers instead of a second directory scan. The decision starts no process, so
`--dry-run` and `--no-install-tools` reach the same answer as a real install. An
ancestor manifest that exists but will not parse is an error naming the file
rather than a silent skip, which would attach the member to an outer lock. A
subdirectory that no ancestor declares does not borrow an ancestor lock, and a
member with its own lock keeps it. Both project detection and ancestor lookup
prefer `npm-shrinkwrap.json` over `package-lock.json`, so fingerprinting, recording
and verification use the same lock npm reads. npm skips zero-byte files before
parsing. An empty local lock still establishes ownership, so the member cannot
borrow an ancestor lock to pass the frozen check.

Ownership decides only *which lock is effective*, not *what gets installed*: the
command, cwd, install scope and recorded manifest stay the member's. For a single
member using an ancestor lock, osdk passes `--workspace=.`, `--workspaces=true`
and `--include-workspace-root=false` from the member directory. npm lets the
environment and `.npmrc` override an implicit workspace selection. A group replaces
`.` with the selected paths. A group that includes the root uses its command
after checking for conflicting `workspace` or `workspaces` settings.
These scope switches are excluded from the group policy comparison and shared
execution fingerprint. Removing the root lock
fails the frozen check and names both the member directory and the searched
workspace root; a non-frozen run downgrades to `npm install` and says a lockfile
will be created or updated.

A local project with no workspaces of its own passes `--workspaces=false` to
prevent npm from switching to an ancestor. A nested root cannot install in full
if npm would switch to its parent. Coordinated members then run from one member
with relative filters. Even a filtered npm install can clear other members’
`node_modules`. osdk rejects conflicting selections before scheduling, locks
the root and independently locked members in path order, then checks for local
receipts. The default outputs track `node_modules/.package-lock.json` once seen
so an empty directory after a cleanup cannot count as fresh.

An install started in a workspace root could still climb above the config
ceiling. After authorization, osdk runs `npm prefix` offline with scripts off,
using the same executable and environment. It must return only the expected
absolute path within 15 seconds or the configured timeout, whichever is shorter.
Failure leaves previous evidence untouched. Listing, previews, verification and
cache hits skip this check. Earlier records cannot prove their actual scope, so
the first install after an upgrade refreshes them.

The result is carried on the same `NativeLockOwner` channel Cargo uses, dispatched
by provider. Freshness inputs are the member manifest, the root manifest and the
root lock. The built-in plan replaces both default npm lock paths with the
effective one. A custom `run` has no inferred owner and tracks both local npm
lockfiles by default. The required `node_modules`
output and the `node_modules/.package-lock.json` receipt read by `--verify` both
resolve at the owner root, because npm hoists the installation there. The
`osdk.lock` entry records the member manifest plus the root lock's path relative
to `osdk.lock` (for example `../../package-lock.json`), kind and sha256, and no
workspace coverage; it falls back to an absolute path only when no relative
spelling exists. Verification compares the recorded digest with the effective lock in
the current checkout. A member that gains its own lock uses that new file even
if the recorded relative path still points to a valid ancestor lock. A former member
without a local lock reports a missing lock. Discovery criteria (`detect_in`, double-lock conflicts, the pnpm member
other-installer exemption) are unchanged: an ancestor lock enters only at planning
time and never makes a member look like it has its own lock.

Members of one workspace share the ownership root's `node_modules`, and `npm ci`
replaces it as a whole. The ownership root therefore stores **one round of
install evidence**: the members that command actually installed (relative to the
root, `/`-separated), each member's input fingerprint, and the execution
configuration it used. A single-member install records only that member; a root
install records only `.` (the root itself); a call that selects several members
becomes one `npm ci` with `--workspace=<member>` for each and records every
member by the plan it actually ran, instead of running installs that clear each
other. Freshness requires all three to agree: the member appears in the
evidence, its input fingerprint matches, and the execution configuration
matches. A root round records only `.`, so installing the root never makes a
member fresh and never revives a member fingerprint from an earlier round. An
old cache that has only paths and no per-member fingerprints is treated as
stale, so the next selection reinstalls. A cache written before this evidence
existed is stale too, for the root project as well: its old provider hash can
still match while the shared `node_modules` is member-scoped, so the first run
at the root after the upgrade reinstalls once and records a complete round. The
evidence is cleared before an install starts; if the command fails it stays invalid, so selecting any member
again reinstalls.

The execution configuration includes the install policy npm actually applies:
the inherited `NODE_ENV`, `npm_config_omit` / `production` / `include` / `only`,
overlaid with `[deps].env`, resolved by npm's precedence (environment above
`.npmrc`, and `NODE_ENV=production` supplies a default `dev` only when no `omit`
is configured) into whether `devDependencies` are omitted. Execution, the
ownership-root fingerprint and `--verify` share that one policy, so setting or
unsetting `NODE_ENV=production` invalidates the previous round and reinstalls
under the new policy instead of treating a tree that omitted dev dependencies as
up to date. An empty environment value is skipped the way npm skips it (falling
back to `.npmrc` or the default); only an explicit `.npmrc omit=` overrides the
`NODE_ENV` default. The user `.npmrc` location comes from that same effective
environment: a `npm_config_userconfig`, `npm_config_globalconfig`, `HOME` or `USERPROFILE` declared in
`[deps].env` replaces the inherited one, so execution, the ownership-root
fingerprint and `--verify` read one config file. Windows treats `UserProfile`
and `USERPROFILE` as the same variable. Unix distinguishes them. A relative path is resolved
against the npm child's working directory (the member directory when a member
is selected), so these checks read the file npm itself reads. Planning
replaces a relative value with the absolute file it reaches from that
directory, and the group comparison, the fingerprint, `--verify` and the
command itself all use that one path. Otherwise an inherited config could make
`--verify` treat a missing dev dependency as omitted by design.

When `--verify` finds no usable cache -- a moved checkout whose old absolute
root key no longer resolves, or evidence with no fingerprints -- it does not
trust the root receipt alone. It resolves each selected member's declared
dependencies against the current workspace lock to the location npm should have
used: from the member directory upward, the first `<dir>/node_modules/<name>`
present in the lock. It then requires the native receipt to record that same
location with the lock's version, and checks the package on disk. A workspace
link has no version to compare, so the receipt must record the lock's link
target instead, and the symlink or junction on disk is followed to where it
actually resolves. A link repointed at another member that still exists is a
directory whose locked target exists too; only comparing destinations finds it,
and the finding names both the expected and the actual target. Two members
that depend on the same name at different versions therefore map to different
lock locations, so a same-named directory at the root cannot make the nested
member pass. The correct member still passes after moving to a new path, while a
removed dependency, a version replaced by a sibling's install, or a removed
member fails. When the cache exists and names only a different member, verify
reports that failure directly instead of hiding it behind the root receipt. The
`auto` preflight still only checks freshness and never runs this deep check.

Coordinating members of one root feeds into the existing `depends` scheduling: the
combined command waits until every selected member's **external** prerequisites
have run, while dependencies between the members themselves are satisfied by that
one command. A `depends` step (for example one that generates a local package
file) therefore cannot be preempted by an earlier member in the same root. The
root install, a single-member install and a multi-member install share the
ownership root's install lock, so two terminals installing different members do
not replace the same `node_modules` concurrently. The combined command carries a
single execution configuration, so planning compares the group's plans and
effective settings first: any difference in build-script permission,
environment, offline flags, source/tool selection, resolved tool versions (for
example a `.nvmrc` Node pin), `dir` or timeout is an error asking for identical
settings, never the first member's permission or runtime applied to the rest.
The environment is compared after anchoring: two members that declare the same
relative `npm_config_userconfig` which reaches a different file from each
member's directory cannot be satisfied by one command, and the error names
both files. Different spellings that reach one file may be merged, and the
root command reads that file by its absolute path.
Only a compatible group runs, and each member records its manifest, lock
entry and success fingerprint from the plan that actually executed.

Single items and coordinated groups use the same `run_unit` lifecycle: preview
or early non-shared freshness skip, installation lock and recheck, tool
preparation and any required Cargo replanning, old npm evidence invalidation,
command execution, then successful member and ownership-root publication. Only
command construction differs: singles keep their cwd and arguments; npm groups
add the selected workspace arguments at the ownership root. System policy never
reuses success caches before or after the lock and writes no portable records.

## The auto gate: freshness only, never a deep scan

`auto` defaults to `true` and covers a bare `install`, `run` and `exec`. That
default rests on a measured premise: the freshness check is cheap enough to sit in
front of every command.

Measured (via .NET SHA256, a conservative upper bound -- blake3 is faster): 0.16ms
for a 20KiB lock, 0.39ms for 200KiB, 2.06ms for a 2MiB monorepo lock. These
figures measure hashing. A fresh Cargo member with a shared lock still runs
the offline workspace query described above. A freshness hit skips the
install and the installed-file scan.

That draws a hard line: **the auto gate never runs `--verify`**. Deep verification
reads the package manager's own receipts entry by entry (Python's
`dist-info/RECORD` with per-file size and sha256, Node's
`node_modules/.package-lock.json` with per-package integrity), which takes seconds.
Putting a seconds-long scan in front of every `osdk run` does not produce "safer";
it produces users who switch the mechanism off. So `materialize_auto` passes
`verify: false` and `--verify` stays explicit.

Nothing was holding that constraint at first. Mutating the auto path to
`verify: true` left the whole suite **green** -- the most expensive promise in the
feature had no guard at all. The fix was to lift the option set out of
`materialize_auto` into `auto_options()`: it goes from "a literal buried inside one
call" to "a value a test can read", and its four assertions (no verify, no force,
auto-only, tools allowed) each fail under the matching mutation.

The three valves live in one predicate, `wants_auto_deps`, rather than scattered
across match arms:

| case | why it does not trigger |
| --- | --- |
| `osdk install node@22` | an operand means "install this tool"; also rewriting the dependency tree is a side effect nobody asked for -- the same reasoning behind explicit operands skipping lock replay |
| `--no-deps` | a single-invocation escape hatch, present on all three entry points |
| `run --dry-run` | having no effects is the entire point of the flag |

`auto = false` disables only automatic runs, not an explicit `osdk deps` -- naming
the command is itself the opt-in. Conversely, `auto` is not a trust matter: the
timing changed, not the danger of what gets installed, so the tiers stay as they
were (no trust by default, custom index as `WeakensVerification`, opting into
source builds as `ExecutesCode`), and a custom provider's `run` remains
`ExecutesCode` unconditionally.

`DepsProviderEntry`'s `Default` is written out rather than derived, because `derive`
would give `auto: false` while the field's serde default is `true`. When those
disagree, an entry built in code does not mean what a parsed one means -- and that
divergence stays invisible until some test constructs an entry and draws a false
conclusion about real config from it.

## Freshness

Same shape as `tasks::freshness`: the input hash goes to
`<cache>/deps/<first 16 of blake3>.toml`, never into the project.

The hash covers the contents of `sources` **and the effective command string,
environment included**. Env has to be in it because yarn berry blocks scripts
through `YARN_ENABLE_SCRIPTS` -- leaving it out would hash a scripts-blocked and
a scripts-allowed run, two materially different things, identically.

Undeclared `sources`, or declared sources matching zero files, never count as
fresh. `tasks/freshness.rs` records this vacuous-truth trap: a predicate matching
nothing is trivially satisfied, dressing up "nothing was checked" as "nothing
changed".

`pip-requirements` and custom `uv` commands have another implicit input: the
files a requirements or constraint file pulls in with `-r`/`-c`. They are not on
the command line, but uv reads them. Freshness resolves each reference relative
to the file that names it and folds the closure into the hash, so editing a file
one or more levels down is stale. `-` (stdin), remote URLs, and `${VAR}` paths
cannot be resolved during the check: stdin is not consumed, and the others are
neither fetched nor interpolated -- the closure is marked incomplete, the
provider is stale, and `--explain` prints the reason under
`tracked inputs incomplete`. Running the installer once more is cheaper than
claiming "up to date" from an incomplete input list. A `file:` URI also needs
URL parsing to name its target, which freshness does not reimplement: every
`file:` reference (`file:/...`, `file:///...`, `localhost`, `%XX` escapes,
relative paths, and non-local hosts) is marked incomplete and stale, so the
installer runs every time. It is never joined onto the project as a `file:/...`
path that never exists. A missing referenced file
stays in the hash (the zero-byte marker); an unreadable one is dropped from the
hash and marked incomplete instead of turning every deps command into an I/O
error. The closure de-duplicates by lexical path key within each command-line
entry and each requirements/constraint category, which converges on cycles; the
entry files count too. A file shared by two command-line entries, or reached
from both a requirements and a constraint traversal, is read and counted again,
so the cap is 64 cumulative file visits, not 64 distinct files. Exceeding it
marks the closure incomplete and stale rather than silently truncating it. The
path read keeps its original spelling; only the visited key is normalized. The
`tracked inputs` line in `--explain` lists these derived inputs (paths only,
never contents).

## What the lock records

The `[deps.<provider>]` section records what another machine needs to reproduce
*the same* install: the installer and its version, the runtime that drove it, the
manifest path and sha256, the native lockfile's kind/path/sha256, the effective
command, and the registry.

Deliberately **not** recorded: absolute paths (one machine's locations), the
contents of `node_modules` (that is the native lockfile's job -- osdk does not
keep a second dependency graph), and credentials.

Relative paths written into the lock are normalized to `/`, because the value is
committed and read on other platforms. The read side accepts both separators via
`split(['/', '\\'])`.

The section carries `skip_serializing_if`, so it is absent when empty: existing
locks serialize byte-identically and an older binary does not trip over an extra
table. The read-back path is covered by a test, because AGENTS.md records that
`pypi` once wrote an `installer` nothing read back, so re-locking silently
overwrote the promise the lock had recorded.

## Measured versions

The Windows x64 dependency installation and script-control checks on 2026-09-22
used Node v22.23.2, npm 10.9.8, pnpm 9.15.1 and 12.5.1, yarn 1.22.19 and 4.6.0
(via corepack 0.34.6), and bun 1.4.2.

Whether a script actually ran was determined by having it append a line to a
marker file and then reading that file -- not by the exit code, which being 0
proves nothing about scripts not running.

The pnpm L2 verification checks on 2026-11-27 used Linux x86_64, Node v22.23.5,
and pnpm 9.15.1 and 10.34.2. Both versions installed the same tarball to check a
clean installation, a same-length file edit, and a missing index.

`deps.<provider>.run` also overrides built-in commands; use an argv array such as `run = ["pnpm", "install", "--offline"]` to preserve argument boundaries. Overrides require trust and cannot guarantee frozen installation or disabled scripts. `timeout = "5m"` bounds each command and its process tree. `outputs = []` disables output tracking. Legacy source fields have been removed; see the unified package-source guide.

### Per-project dependencies

Sub-projects need no osdk configuration. Root declarations select providers and override defaults field by field:

```toml
[deps]
roots = ["apps/*"]
[deps.npm]
[deps.pnpm]
[deps.projects."services/api".pip-requirements]
auto = false
[deps.projects."apps/web"]
disable = ["pnpm"]
[deps.projects."apps/web".npm]
outputs = []
```

`auto = false` keeps explicit `osdk deps` available; `disable` removes a provider from all execution. Arrays replace defaults, including empty arrays; environment keys merge. Ownership comes from manifests and native locks before filters are applied. Contradictory locks or multiple eligible managers fail. Overlapping roots produce one plan per canonical project/provider, including calls from subdirectories. Conflicting overlapping project overrides fail. `--filter .` selects the root and other filters exclude it; `--list --all --explain` shows selection, effective options and commands. `[task].roots` aggregates tasks separately.

Native pnpm and uv workspace members are discovered only below explicitly declared workspace roots. Native member patterns and exclusions define membership; unrelated nested projects remain separate. Selecting a member expands to one shared root installation and explains that expansion. uv workspaces run `uv sync --all-packages` (ordinary root sync does not cover all members). Shared options must agree, including auto/disable, commands and indexes; conflicts and member-owned lockfiles of the workspace's own installer (such as a member `pnpm-lock.yaml`) fail. A member's lockfile of **another** installer (such as a `package-lock.json` kept for a separate npm deployment) does not decide ownership: the shared installation runs at the root and pnpm itself ignores it. osdk neither reads nor changes that file and lists it as a `note:` under `--list --explain`. A member with neither a `packageManager` declaration nor a lockfile of the workspace's installer belongs to that installer even when other providers of the ecosystem are enabled (such as `[deps.npm]` for a separate project in the repository); outside a workspace the same directory is still ambiguous. A member's own `packageManager` declaration still applies, and two lockfiles in a workspace root or a standalone project still conflict. Freshness includes workspace declarations, member paths/manifests, shared locks, effective options and installed tool versions. Native successful coverage is recorded in managed deps state; a custom override has unverified coverage. Installation and state recording are serialized by project within the same osdk cache. Native recursive patterns need a directory prefix (`packages/**`); bare `**` is rejected. npm native workspaces do not use this shared installation: a member takes the nearest root lock for a frozen install but still runs in the member directory with the member's scope, as described in "npm workspace lock ownership" above.

Explicit inheritance: a child `osdk.toml` can set `extends = "../../osdk.toml"`. Directory nesting alone does not inherit configuration. Priority is CLI/environment, child fields, explicitly inherited ancestor fields, user configuration, then defaults. Maps merge by key (including env); scalar values and arrays replace, so `false` and `[]` are meaningful. Inherited dependency sources/outputs/dir and task dir/file paths belong to their declaring file. Keep discovery roots/projects in the catalog root; a discovered child cannot redefine the catalog. Per-project declarations supply defaults to an inheriting child, whose explicit provider fields take precedence. An independent child config declares its own providers. Root and child dependency calls use the same catalog and effective provider/tool options. Each executable or source-changing config file in the chain needs its own trust; trusting a child file does not trust its parent. Self cycles, non-ancestor references and repository-boundary escapes fail. Task aggregation stays separate in `[task].roots`; inherited runner defaults are materialized into rooted task definitions.


Migration: explicit `sources`/`outputs` paths now belong to their declaring config file, including root declarations for sub-projects; prefix them with the project path where needed (for example `sources = ["apps/api/package.json"]`). Built-in default paths still belong to the detected project. `sources = []` removes default inputs and cannot establish freshness; shared pnpm and uv installs retain mandatory membership and lock inputs. Child tool options and source settings apply during automatic tool preparation; shared workspaces require one consistent effective tool context.

Bare `depends` names order providers in the same project or shared workspace; use `//path:provider` for a different installation unit. Selection does not implicitly enable omitted dependencies. Shared member package-manager version conflicts fail.
Run `osdk run deps-monorepo-live` to check small npm and Python projects. The task starts with
`deps-monorepo-selftest`, which checks exit codes, isolation, URL masking, timeouts and process cleanup.
The live run checks installed files, workspace coverage, changes to members, inheritance, automatic
installs, disabled providers and locked or offline failures. A child can clear inherited exclusions with `disable = []`.

To keep the per-command logs, run
`python scripts/test-deps-monorepo.py --bin target/debug/osdk --record-dir <dir>`.
Each child uses isolated state and caches. It inherits no index, proxy or toolchain settings.
Logs mask URL credentials and sensitive query parameters.

The shared execution adapter is `package_sources.rs`; version policy is in `version/resolver.rs`. Native file discovery is candidate evidence, not a claim about the native effective winner. See [package managers](../guide/tools/package-managers.md).

`extra_index` history: proposed in `e683830`, added to `DepsProviderEntry` by `d7338bf`; the CLI once used `index.or_else(extra_index)`, incorrectly treating it as a default-index fallback. `60597f6` rejected it; `87a3b7b` moved that rejection to catalog. This change removes the schema field, special rejection and trust keys. Research documents remain historical snapshots. It was never a tools or registries field.
