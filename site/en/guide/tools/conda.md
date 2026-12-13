# Conda Developer Tools

osdk installs toolchains and libraries from conda channels through the `conda:`
namespace. It exists for the things that **are not published as a single
archive**: CUDA, LLVM/clang, and much of the C/C++ cross-compilation ecosystem.

::: tip What makes this backend different
`github:` and `http:` download one archive and are done. A conda package is not
self-contained: `conda:clang` on linux-64 is a 30 KB metapackage whose actual
compiler lives across a dozen dependencies. Installing one therefore means
**solving its dependency closure** first -- this is the only backend in osdk
that carries a SAT solver.
:::

## Installing

```bash
osdk install conda:ripgrep
osdk exec --tool conda:ripgrep -- rg --version
```

Or pin it in a project:

```toml
[tools]
"conda:ripgrep" = "15.2.0"
```

osdk resolves the full closure, verifies each package against its sha256,
unpacks everything into one prefix, and moves that prefix into place only once
every package succeeded. An interrupted install cannot leave behind a directory
that later looks complete.

## Channels

The default channel is `conda-forge`. Use the `channels` option for others:

```bash
osdk install "conda:cuda-nvcc[channels='nvidia,conda-forge']"
```

**Order is priority, not a set.** Earlier channels win, and osdk deliberately
does not sort them -- sorting would silently change which build you get. These
are therefore three distinct install identities:

| Request | Result |
| --- | --- |
| `conda:cuda-nvcc` | Resolved from `conda-forge` only |
| `conda:cuda-nvcc[channels='nvidia,conda-forge']` | Prefer `nvidia`, fall back to `conda-forge` |
| `conda:cuda-nvcc[channels='conda-forge,nvidia']` | Prefer `conda-forge`; may select a different build |

This is not a theoretical distinction. Measured on win-64, `cuda-nvcc` solves to
a 27-package closure under `nvidia,conda-forge` and a 26-package one under
`conda-forge` alone. The two coexist under different fingerprints rather than
overwriting each other.

::: warning cuda-toolkit on Windows requires the nvidia channel
`cuda-toolkit` has **no win-64 build on conda-forge**. Windows users must pass
`channels='nvidia,conda-forge'` explicitly or the solve fails outright. This is
why the backend supported multiple channels from its first version: a
single-channel design cannot express the request at all.
:::

Channel names must be plain names (`conda-forge`, `nvidia`, `bioconda`). URLs,
path traversal, and names containing whitespace are rejected, because the
channel name becomes part of a download URL.

## Use your Conda channels

osdk reads Conda configuration from `CONDARC`, `~/.condarc`,
`~/.config/conda/condarc`, and other Conda locations. `channel_alias` supplies
the base URL for a named channel, `custom_channels` can override the base per
channel, and `default_channels` defines the channels in `defaults`. When
`default_channels` is set and no channels are selected, osdk uses `defaults`.
Only `channel_alias`, `default_channels`, or `custom_channels` activates native
routing. File `channels` does not change tool installation: a file containing
only `channels: [defaults]` retains conda-forge and the original mirrors.
Named channels fall back to `https://conda.anaconda.org` only when they are absent
from `custom_channels` and no `channel_alias` is configured.
`CONDA_CHANNEL_ALIAS`, `CONDA_DEFAULT_CHANNELS`, and `CONDA_CUSTOM_CHANNELS`
override files. Once native routing is active, comma-separated `CONDA_CHANNELS`
selects channels; the tool's `channels` option wins. Default channel lists merge
and deduplicate with environment and later file entries first; maps merge by name.
Unsupported related `#!final` / `#!top` / `#!bottom` directives warn and use
normal precedence. Directives on unrelated settings do not affect installation.

Version lookup, dependency solving, and package downloads use these channels
exclusively. Use anonymous HTTP(S) URLs. URLs with credentials and unsupported
settings such as `custom_multichannels` stop the operation with a warning.
To override, add a custom source with `osdk source add conda:<package>` and
select it with `--source <id>` or `osdk source pin conda:<package> <id>`.
Built-in and custom pins override native routing; `source list` remains manageable
regardless of native configuration. Unpin restores native routing.

## Mirrors

osdk ships anaconda.org upstream plus three mirrors (TUNA, BFSU, NJU), managed
with the usual `osdk source` commands:

```bash
osdk source list conda:clang
osdk source test conda:clang
osdk source pin conda:clang tuna
```

**Upstream is preferred by default, deliberately**, which is the opposite of
what a latency measurement alone suggests. Only upstream publishes CEP-16
sharded repodata; the mirrors serve whole-subdir `repodata.json` files. Measured
from Beijing running `osdk lsr conda:clang`:

| Source | Time | repodata downloaded |
| --- | --- | --- |
| Upstream (sharded) | 1.8 s | 1.6 MB |
| Mirror (full) | 27.6 s | 445.9 MB |

The mirrors are genuinely faster per byte (4.5 vs 3.4 MB/s), but 1.3x cannot pay
for 278x the bytes. They remain in the list as failover for when upstream is
unreachable: a repodata request or dependency solve tries the next base, and
each solved package URL is rebased across the ranked sources with per-candidate
download and SHA-256 verification.

If you explicitly `osdk source pin` a mirror, osdk respects that choice and
downloads the full repodata from it. An installed version is reused only when its
recorded channels match the selected source. Switching sources installs a new prefix;
missing old provenance is revalidated, and a failed switch leaves the old prefix intact.

## Versions

```bash
osdk lsr conda:clang        # list remote versions
osdk list conda:clang       # list installed
```

Conda versions are not semver (`2024.06.1` and epochs such as `1!1.2` both
occur), so osdk orders and classifies them using conda's own version ordering.
That is why `9.0.1` sorts before `10.0.0` rather than lexicographically.

## Platform support

| Platform | conda subdir |
| --- | --- |
| Linux x64 | `linux-64` |
| Linux arm64 | `linux-aarch64` |
| macOS x64 | `osx-64` |
| macOS arm64 | `osx-arm64` |
| Windows x64 | `win-64` |
| Windows arm64 | `win-arm64` |

conda-forge builds no 32-bit targets, and requesting one produces a clear error
rather than an empty solve.

win-arm64 is a newer subdir with noticeably thinner coverage than the others:
`clang` has 16 builds there starting at 22.1.8, against 123 versions on
linux-64. When a package has no build for it the solve fails and says why,
rather than quietly installing a different architecture.

## Which commands get exported

A conda prefix holds the whole dependency closure, so its `bin` directories
contain much more than the package you asked for. `conda:clang` resolves to 16
packages, and its `bin` ends up with `xmllint`, `zstd` and the ICU tools next to
the compiler.

**By default only the requested package's own commands are exported**, based on
the file list conda records in `info/paths.json`. `conda:clang` therefore
publishes three:

```bash
osdk where --bins conda:clang
# ...\installs\conda\clang\23.1.1\b3-v2-c48200a0...
# published (3): clang, clang-cl, clang-cpp
# withheld (21): clang++-23, clang-23, derb, ..., xmllint, zstd
```

Withheld commands are still installed in the prefix; they simply get no shim and
stay off PATH. To bring one back, use `expose`:

```bash
osdk config set shims.conda:clang.expose "xmllint"
osdk reshim
```

::: danger Do not use `shims.include` to recover a single command
`include` is an **allowlist over every tool**: once non-empty, any name not listed
gets no shim. Using it to recover one command also declares "and no other tool" —
in practice that took 646 shims down to zero, with `cargo`, `go` and `node` all
gone.

Use `expose` to recover (additive, only ever adds), and the per-tool
`shims.<tool>.include` to narrow one tool (scoped to that tool alone). See
[Choosing which commands reach PATH](../basics/path-control).
:::

There are two kinds of metapackage. `conda:mysql` owns no commands itself, but its
direct dependencies `mysql-server` and `mysql-client` start with `mysql-`, so
`mysqld`, `mysql` and `mysqladmin` are published by default and are usable right
after install. Only the solved main package's direct `depends` count: the closure
is not searched recursively, no package name is special-cased, prefix filenames
are not scanned, and extra `with` packages are not a qualification. `conda:m2-base`
depends on `m2-coreutils`, which does not start with `m2-base-`, so nothing is
published for it on that basis.

A metapackage without same-prefix components (`conda:m2-base`) installs only a
few files of its own and owns none of the commands in the prefix, so nothing is
shimmed by default and you expose what you need:

```bash
osdk config set shims.conda:m2-base.expose "make,sh,bash,tr,awk"
osdk reshim
```

`make` is then callable directly, while the `ls` and `test` you did not list stay
out of the way of their Windows namesakes. If the tool was installed globally with
`osdk use -g`, add `-g` to `config set`; a project-level expose does not apply to a
global install:

```bash
osdk config set -g shims.conda:m2-base.expose "make,sh,bash,tr,awk"
osdk reshim
```

A package that already has commands of its own (`postgresql`, `ruff`) is not
widened; its behavior is unchanged.

An older install of `conda:mysql` did not save component ownership or the main
package's direct dependencies, so it cannot be backfilled in place. Reinstall it
once; existing `expose` / `exclude` settings are kept.

The reinstall inherits the **currently effective** `[tools]` entry: `@8.0.33`
pins only the version, not `channels` or `with`. A same-name project entry
overrides the global one, so outside the original scope or after a one-off
option change the shorthand `osdk install --force conda:mysql@8.0.33` builds a
different identity and leaves the original global prefix's ownership stale. Read
the original `channels` / `with` from the selecting `[tools]` entry (`osdk config
path` prints the user config location) or from `identity.material_options` in
that prefix's `.osdk-install.json`, and carry them into the request when a
project override or one-off option exists:

```bash
osdk install --force "conda:mysql[channels='conda-forge',with='ruff']@8.0.33"
osdk reshim
```

Omitting a field is only safe when the **currently inherited value is absent
too**. If the original install had no `with` but the current project sets
`with = "jq"`, an explicit request still inherits `jq` and builds yet another
identity. Leave the directory that carries that tool's project override (return
to the original selection scope, or any directory without that project entry)
before reinstalling. Do not pass `with=''` to clear it: config validation
rejects an empty `with` as a typo.

Only with the default channel, no `with`, and no override for this tool in the
current scope can you use `osdk install --force conda:mysql@8.0.33` directly.
Run the reinstall in the original selection scope, and confirm there that the
entries are published and runnable:

```bash
osdk where --bins conda:mysql
mysqld --version
```

All three lists accept `*` and `?` globs, and `exclude` is applied last so a broad
list can be trimmed. These rules are shared by every backend, not specific to
conda.

`config set` writes to the project config by default; `-g` targets the user
config:

```bash
osdk config set -g shims.conda:clang.expose "xmllint"   # every project
osdk config get shims.conda:clang.expose                # effective value
osdk config unset shims.conda:clang.expose              # back to default
```

`shims` settings do not require trust: they only decide which commands get a shim,
and execute nothing. See
[Which keys require trust](../config/trust#which-keys-require-trust).

::: tip A missing record is not an empty one
When reading back an installed prefix, only a missing osdk-written
`.osdk-conda-paths.json` counts as unknown ownership: the old strategy then
exports the whole prefix rather than nothing, and extra commands can be narrowed
afterwards. At install time, once the main package is matched, a missing or
unparseable in-package `info/paths.json` is the other case: ownership is known to
be empty (`Known(empty)`), the package itself has no commands, and a metapackage
follows the same-prefix component rule above, staying empty when no component
matches. It does not fall back to the whole prefix. A record that exists but is
empty likewise means ownership is known and there are no commands.
:::

## Lifecycle commands

```bash
osdk current conda:ripgrep
osdk where conda:ripgrep@15.2.0
osdk --yes uninstall conda:ripgrep@15.2.0
osdk reshim
```

For the details of solving, mirror selection, identity fingerprinting, and
install publication, see
[Conda Developer Tool Implementation](../../internals/conda-tools).
