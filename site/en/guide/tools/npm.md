# npm Developer Tools

Configuration reference: [applicable tool_order sources](../config/tool-selection#tool-order-reference), [project source diagnostics](../config/tool-selection#inspect-sources), and [this tool’s selectors, managed variables and cache overrides](../config/tool-environment#per-tool-environment).

osdk accepts command-line packages from an npm registry through the
`npm:<package>` namespace. `osdk use` is context-aware: it can add a tool to a
real Node project, install it as a user-wide global tool, or retain the original
isolated osdk installation when there is no Node project.

::: tip Distinguish the two names first
`npm@11.5.2` installs the npm package manager. `npm:prettier@3` selects the
Prettier package from the npm registry. To select the registry package literally
named `npm`, use `npm:npm`.
:::

Upgrade an existing global package with `osdk upgrade -g npm:prettier`, or use
`osdk upgrade -g` for all applicable global selections. This preserves user version
constraints, installer options, `when`, and `lazy`, and updates the user lock.
Change constraints with `osdk use -g npm:prettier@latest`. The current project does
not participate in this global upgrade path. A unique installed global command
also works, for example `osdk upgrade -g prettier`. Multiple owners require a full
tool ID or configured alias; project installs and external PATH commands cannot
become global upgrade targets.


## How `use` chooses the scope

| Command and context | Installation target | Configuration and lock |
| --- | --- | --- |
| `osdk use npm:prettier@3` below a `package.json` | The nearest real Node project | `osdk.toml`, `osdk.lock`, the native package lock, and a local curated command generation |
| `osdk use --global npm:prettier@3` | An osdk-controlled global prefix | User `config.toml` and user `osdk.lock`; the current project is ignored |
| Local `use` with no `package.json` in the ancestor chain | The legacy isolated osdk install | The normal project pin plus an osdk-owned synthetic project and shim |

The nearest regular `package.json` is a hard project boundary. osdk does not
fall through a malformed or symlinked nearer manifest to an outer project.
Explicit `osdk install npm:...` and `osdk exec --tool npm:...` continue to use
the isolated managed-tool flow; project mutation is specific to local `use`.

## Add a tool to a Node project

Run `use` anywhere below the project root, then enable shell activation:

```bash
cd my-app/packages/web/src
osdk use npm:prettier@3
eval "$(osdk activate bash)"
prettier --check .
```

osdk resolves and installs a managed Node first, then adds Prettier to the
nearest project. If the package already appears in `dependencies`,
`devDependencies`, `optionalDependencies`, or `peerDependencies`, it remains in
that section. A new package defaults to `devDependencies`. A package present in
both peer and development dependencies retains both roles. Project adds always
disable lifecycle scripts.

After the installer returns, osdk verifies the installed package name and exact
version, its declared `bin` targets, and the corresponding launchers under
`node_modules/.bin`. A missing executable, an identity mismatch, or a path that
escapes the package fails closed.

It then publishes only the configured package's declared, validated commands in
an immutable osdk-owned generation:

```text
.osdk/npm-bin/generations/<sha256>/bin/
```

The generated launchers still execute the package's real declared targets under
`node_modules/<package>`; the package manager's broad `node_modules/.bin` is
used for post-install validation but is never placed on PATH by osdk. As more
npm tools are configured, a new generation retains only selections whose exact
configured specs still match the project. Conflicting command names fail closed.

The operation also writes or updates a structured project selection similar to:

```toml
[tools]
node = "22.17.0"
"npm:prettier" = { version = "3", installer = "npm" }
```

The exact managed Node version and concrete installer are recorded together. An
existing Node tool entry keeps its other options. Declaring an npm tool does not
itself require trust -- installs pass `--ignore-scripts` by default -- so later
edits to `[tools]`, added packages and version changes never ask for
`osdk trust` again; only writing a governed key does. See
[Which keys require trust](../config/trust#which-keys-require-trust).

## Installer selection

Before changing the project, osdk reads the nearest `package.json` and the
recognized native locks beside it. Automatic selection consults three signals in
a fixed order and stops at the first one that answers:

1. `package.json#packageManager`, then `devEngines.packageManager`, as the
   project's own statement of which installer owns the tree.
2. The installer that owns an existing recognized lock, so a project keeps the
   manager that already wrote its lockfile.
3. The configured default, which applies only when the project states nothing.

Recognized lock formats are npm `package-lock.json` / `npm-shrinkwrap.json` v2
or v3, and pnpm v9. A declaration and the one existing native lock must agree;
two or more recognized lockfiles are rejected as ambiguous before anything is
changed. Automatic mode accepts declared npm or pnpm; another manager requires
an explicit supported installer choice.

The fallback in step 3 ships as npm and is configurable:

```toml
# config.toml
[settings.npm]
default-installer = "npm"   # or "pnpm"
```

`OSDK_NPM_DEFAULT_INSTALLER` overrides it for one invocation. Because it is only
consulted last, changing it never takes a project away from the installer it
declares or already has a lockfile for.

Choose an installer explicitly when required:

```bash
osdk use npm:prettier@3 -o installer=npm
osdk use npm:prettier@3 -o installer=pnpm
```

An explicit choice overrides the package-manager declaration, but it still must
be compatible with the incumbent lock: npm and pnpm will not overwrite each
other's lock. The installer is selected before mutation and is invoked at most
once. A failed npm or pnpm operation is returned directly; osdk never replays it
through a different installer.

## Project activation and trust boundary

For a trusted npm-bearing project configuration, the shell hook prepends only
the active curated `.osdk/npm-bin/generations/<sha256>/bin`. It never adds the
raw project `node_modules/.bin`. Activation is read-only and enables the curated
directory only when all of these checks pass:

- the trusted `osdk.toml` belongs to the same root as the nearest regular
  `package.json`;
- `.osdk/npm-bin/current` is a valid regular JSON pointer to a generation whose
  schema, platform, content-derived ID, and manifest agree;
- all owned `.osdk/npm-bin` directories remain non-symlink directories inside
  the project, and the generation contains exactly its declared files;
- every published package/spec still matches trusted project configuration,
  and its installed name, exact version, declared targets, and curated
  launchers all revalidate;
- the curated generation does not provide `node`, which could replace the
  selected managed runtime.

If the pointer, generation, or any target is absent, stale, modified, or unsafe,
the hook omits the entire curated directory. When valid, the curated commands
precede osdk shims and managed runtime paths. A successful `use` publishes a
generation—building new content through staging—and atomically replaces the
`current` pointer; older completed generations may remain as disposable local
state.

Add the narrow derived directory to an ignore file at that package root:

```text
/.osdk/npm-bin/
```

For a repository-root rule that should cover nested workspace packages, use
`**/.osdk/npm-bin/`. Prefer either narrow rule to ignoring all of `.osdk/`, so
future project metadata under that directory can still be committed deliberately.

## Install a global npm tool

Global scope ignores the current project's manifest, declaration, and locks --
including its Node pin: a global tool runs on the Node it was installed with (the
user-global `node` pin, or the newest installed Node), in every directory:

```bash
# The configured default installer is used; npm out of the box.
osdk use --global npm:prettier@3

# Use a managed native package manager explicitly.
osdk use -g npm:eslint@9 -o installer=npm
osdk use -g 'npm:@antfu/ni@0.21.12' -o installer=pnpm
osdk where --global 'npm:@antfu/ni'
osdk uninstall --global 'npm:@antfu/ni@0.21.12'
```

osdk installs the selected Node and the requested package manager. Each
installer then runs its real global-add operation in an osdk-controlled prefix:
npm uses `install --global --prefix ...` and pnpm uses `add --global`. osdk
adapts the resulting native global layout, validates the selected package and
its declared commands, and publishes only those commands through osdk shims.
Neither mode writes to the ambient Node installation or the current project.

The selected version and installer are written to the user configuration, and
basic package, scope, Node, installer, and optional native-lock identity are
written to `$OSDK_CONFIG_DIR/osdk.lock`. npm global installs do not produce a
dependency lock, so no native-lock identity is recorded for them. pnpm's
`pnpm-lock.yaml` remains in its controlled install directory.

`where --global` resolves only against global npm installations and ignores a
project selection. `uninstall --global` removes the canonical global root and
any explicitly global legacy root, then removes the matching user config and
user-lock entries plus shims that no other installed tool owns. These metadata
changes and the install removal are serialized and rolled back together on a
failure.

## Direct `npm i -g` / `pnpm add -g` are managed too

Even without `osdk use --global`, running the managed package manager's own global install
command through an osdk shim redirects it into a controlled directory (npm's
`npm_config_prefix` points at `data/global/npm`, pnpm's `PNPM_HOME` at
`data/global/pnpm`) and **reconciles automatically after the command exits**: newly
installed commands get shims immediately and removed commands are cleaned up -- no
manual `osdk reshim` required.

```bash
npm i -g @anthropic-ai/claude-code
pnpm add -g cowsay
# Effective as soon as the command exits; just type the command name
```

The unified global-install coverage (including Yarn, Bun, Deno, and self-contained
native tools such as Go/Cargo) is described under
[JavaScript package managers → Automatic global-install management](./package-managers#automatic-global-install-management),
including storage persistence across Node switches, runtime selection outside projects, native-addon rebuilding, system managers and native output overrides.

Managed npm also persists the shared prefix as its native default, so direct
invocation without shell activation defaults to `data/global/npm`. Run
`osdk reshim` after upgrading to update existing installs; it does not move old
packages. User npm configuration and explicit prefix overrides still apply.
Direct invocation does not run post-exit shim reconciliation; run `osdk reshim`
afterwards to publish commands.

For legacy packages inside a Node version directory, inspect `osdk doctor` and
follow the [Node migration workflow](../runtimes/node#move-legacy-node-global-packages-into-the-shared-prefix)
with `node migrate-packages --from VERSION --to-global`. Use
`--keep-shared --package NAME` to keep the shared copy and remove the old one.
Use `--package NAME` alone to replace the shared copy with the Node copy.

### When global install scripts are blocked

Through the npm shim, `global=true` in the user npmrc triggers the same global diagnosis and source recording as `-g`. CLI flags take priority over environment, user, global and builtin configuration. `--no-global` overrides configured global mode and installs into the local project.

From npm 12 on, global installs do not run a package's declared `preinstall`,
`install`, or `postinstall` scripts by default; from pnpm 10 on, unapproved build
scripts are skipped. The package is still installed and the command may still
exit 0, but files those scripts should have produced (native binaries,
completion scripts) can be missing. After a global install or update through an
osdk shim, osdk inspects the affected packages read-only and reports which
package declared which scripts, why the effective policy did not allow them,
which config file that policy came from, and the remedy available for the
actual npm/pnpm version.

npm 12 does not save a global lockfile. For installs through its shim, osdk verifies the local archive or npm’s cached resolution metadata and archive, then records the source for `doctor`. A later install or a change to the installed files invalidates the old source. Missing or unverifiable evidence produces an unknown-source hint.

Repeated operations do not repeat a warning when the package version, script policy,
and command targets are unchanged. Uninstalling package A preserves package B’s
diagnostic record, so a later `npm rebuild -g B` stays quiet if B is unchanged.

osdk never edits `.npmrc`, never allows or runs package scripts automatically,
and never changes the command's real exit code. A declared script is not proof
that the install failed: policy and artifacts are reported separately, and an
artifact problem is reported only when a target file is actually missing or
clearly malformed. Whether a script really ran is usually not knowable from
disk, so osdk does not claim the install failed on that basis.

npm 12 allows scripts per package. With `-g`, only CLI/environment, user,
global, and builtin configuration is read; a project `.npmrc` or
`package.json#allowScripts` does not apply, and `npm approve-scripts` is a
project-scoped command:

```bash
# Allow scripts and reinstall the package in one global install
npm install -g --allow-scripts=@scope/native-tool @scope/native-tool
# Persist the allow entry for the current user
npm config set allow-scripts=@scope/native-tool --location=user
```

Entries are matched against a verified resolved source, rather than the package's self-reported name: for a registry
package write the name, `name@*`, an exact version, or several exact versions
joined by `||` (npm ignores semver ranges and dist-tags); for a local tarball or
directory write the `file:` path npm recorded; an alias install is allowed by
the real package name, not the alias. `ignore-scripts=true` overrides the allow
list. The command above also reinstalls the package; when it came from a local
path, link, or alias, add the matching `--allow-scripts=<source>` to the
original install command instead of substituting a registry package. For an
unknown source, verify its permission identity in the original install command, an available native lock,
or `.osdk-script-sources.json` in the prefix, then add the flag to that same command and reinstall.

pnpm 10/11 use their own global policy:

```bash
pnpm add -g --allow-build=@scope/native-tool @scope/native-tool
# or approve builds in that version's global configuration
```

pnpm 11 persists permissions in `allowBuilds` in
`<PNPM_HOME>/global/v11/pnpm-workspace.yaml`, for example
`allowBuilds: {"@scope/native-tool": true}`. Set an explicit denial to `false`.
CLI `--allow-build` overrides the same key; `--ignore-scripts` still takes
precedence. The post-install hint and `doctor` read this global file; they do
not treat `allowBuilds` in the calling project or XDG `config.yaml` as global
permission. Unreadable files or unresolved rules are reported with their location.
Directory aliases of the same pnpm global group produce a single report.

For a local archive, pnpm 11 requires the dependency path from the global
group’s `pnpm-lock.yaml`. A package name alone cannot authorize the archive.
Check the file before adding the exact rule, such as
`--allow-build=tool@file:../tool.tgz`, to the original install command.
Keep the original source for links and aliases too.

npm 11 and older run install scripts by default and do not read
`allow-scripts`, so this warning does not appear. `osdk doctor` reports already
installed global packages -- including `npm:` tools that osdk installed itself
-- with the same inspection, for later troubleshooting. `osdk use -g` installs
in isolation with scripts denied by default and never reads your npmrc; opt in
with `-o allow_builds=true` (see "Build-script policy" below).

Controlled `osdk use -g npm:PKG` and `osdk upgrade -g npm:PKG` also report
script and artifact advisories after installation, with remedies expressed as
osdk `-o allow_builds=...` options. After successful publication, file paths
refer to the final installation directory. On failure, readable packages and
files are inspected before staging cleanup; the original error and cleanup
behavior are preserved. Unchanged policy and artifact observations for the
same installation are not repeated.

## Package and version syntax

```text
npm:<package>[@VERSION]
npm:@<scope>/<package>[@VERSION]
```

Both unscoped and scoped packages are supported:

```bash
osdk use npm:prettier@3
osdk install 'npm:@antfu/ni@0.21.12'
osdk exec -t 'npm:@antfu/ni@0.21.12' -- ni
```

For a scoped package, the first `@` belongs to the scope and the final `@`
separates the version. Shell quoting is usually not required, but single quotes
protect the request from other command wrappers. Omitting the version selects
the latest stable release; prefixes such as `3` and `3.6` select the highest
matching stable release.

## Other lifecycle commands

```bash
# Isolated install or one-shot execution; neither edits package.json.
osdk install npm:prettier@3
osdk exec --tool npm:prettier@3 -- prettier --check .

# Inspect current selection and osdk-owned isolated/global installs.
osdk current npm:prettier
osdk list npm:prettier
osdk where npm:prettier@3.6.2

# The default lifecycle stays project/isolated; opt in to global explicitly.
osdk --yes uninstall npm:prettier@3.6.2
osdk where --global npm:prettier@3.6.2
osdk --yes uninstall --global npm:prettier@3.6.2
osdk reshim
```

Plain `where` follows the configured scope, preferring an isolated copy when
there is no scope hint. Plain `uninstall` only removes isolated copies. The
global installer's settings never select one. If osdk can verify a global
copy but no isolated copy, it reports that the global copy is unchanged.
An isolated copy with a damaged lock can also trigger this message.
`--global` targets the separate global installation.

An explicitly named project alias takes priority, followed by a direct project
package entry, then other project aliases for the same package. Command-line
options override the corresponding project options. A global alias can name
the package but cannot select an isolated copy. Conflicting options at the
same priority stop removal.

Without a project declaration or explicit options, osdk considers all valid
isolated copies of the requested version.
If several match, it exits with an error and leaves them all in place. For
example, use `osdk uninstall 'npm:prettier[installer=npm]@=3.6.2'` for a copy
recorded with npm, or `[installer=auto]` for the default installer setting.

`--global` targets the matching user-wide install. A package added to a real project remains owned by that project and its package
manager. Activated commands come from the curated
generation, whose launchers target the configured package's validated declared
files under `node_modules/<package>`.
`osdk list-remote npm:prettier [FILTER]` lists stable registry versions.

## Build-script policy

Local project `use` always disables lifecycle scripts, for both the native npm
and pnpm delegates. For isolated and global installs, scripts are also disabled
by default. Reviewed packages can opt in with a structured tool entry or a
one-shot option:

```toml
[tools."npm:@scope/native-tool"]
version = "1.2.3"
installer = "pnpm"
allow_builds = ["@scope/native-tool", "esbuild"]
```

| Configuration | Isolated/global effect |
| --- | --- |
| Omitted or `false` | Deny all dependency build scripts |
| `["pkg-a", "pkg-b"]` | Allow only named packages where the selected installer supports an allowlist |
| `true` | Allow scripts throughout the graph; use only after full review |

The one-shot form is `-o allow_builds=esbuild,sharp`. The current osdk npm
install adapter does not support a package-name `allow_builds` list; npm 12's
native command supports per-package `--allow-scripts`, but the managed install
does not use it yet. A named-package allowlist therefore fails before the
install under npm rather than silently allowing the whole graph. Use `true` to
allow scripts in an osdk-managed npm install, or select pnpm when a genuine
per-package allowlist is required.

`true` is delivered according to the managed installer's actual major version.
From npm 12 on, install scripts are blocked by default, so osdk also passes
`--dangerously-allow-all-scripts`; before npm 12 scripts already run by default
and osdk only drops `--ignore-scripts`. If the managed npm's major version
cannot be read, `true` fails before the install.

## Option changes and reinstallation

For osdk-owned isolated and global installs, `installer` and `allow_builds` are
material options in the installation identity, not hints that may be ignored
after a version match. `.osdk-install.json` schema 1 stores a nested `identity`
object containing `tool`, `version`, `platform`, `scope`, `material_options`,
`dependencies`, `materials`, and `install_id`. The `install_id` is a canonical
`b3-v2:` digest of that identity.

The physical root includes this fingerprint, so two identities of the same npm
package and exact version can coexist in one scope. Reuse, activation, shim
dispatch, `where`, `uninstall`, and `reshim` derive the same exact identity from
the active request and select only its root; they never fall back to a sibling
identity merely because its version matches.

Older `.osdk-tool.json` files are scanned only to detect and report legacy
installs. They cannot authorize reuse or execution, regardless of whether their
old inventory schema is 1 or 2; there is no dynamic-inventory schema-1/schema-2
compatibility path. Reinstall to create `.osdk-install.json` schema 1. An offline
reinstall still needs the native lock or graph and warmed cache/store required by
the selected installer. Do not edit either identity file by hand. Project-managed
npm packages remain owned by the real project and its curated `.osdk/npm-bin`
generation, not by these fingerprinted install roots.

## Sources and shared storage

`osdk install npm:<package>`, `osdk exec --tool npm:<package>`, and synthetic
project `osdk lock` use the registry declared in the user's npmrc. Version
lookup, graph generation, and unlocked installation use that registry alone.
The installer receives empty user and global npm configuration. If anonymous
access fails, add a custom `[sources]` entry and select it with `--source <id>`.
With no registry in npmrc, version metadata uses normal source selection across
npmmirror and npmjs. This is distinct from the `[registries.npm]` preflight used
before a managed native npm or pnpm process starts. Project delegates retain the
documented explicit registry precedence. Global delegates run with isolated
configuration inside the osdk-controlled prefix and install anonymously.
Authentication alone in user npmrc files or environment variables (such as an npmjs login
token) no longer blocks public packages; keep your login configuration. Credentials are
not copied into isolated configuration, passed to installers, or sent to mirrors.
Packages requiring authentication remain unsupported. An explicitly declared native
registry keeps its original URL instead of switching mirrors when authentication is
discarded: a known public registry, and equally a private or company one (reached without
credentials; if it requires a login, the install fails and says which registry to use
instead). Scope routing, credentials in the registry URL, unreadable files, custom config
locations, TLS and native proxy policy still fail closed. To pick the registry for global
installs yourself, set `[registries.npm] default` with `[settings.precedence] npm = "osdk"`
in your user configuration; the npmrc `registry` is then not consulted. Authentication in npmrc files
inside managed Node installations is also rejected because those files are not guaranteed
to belong to the isolated user configuration layers. Use an anonymously reachable registry
for this scope. Native `exec`, shim and project delegates retain their authentication behavior.

An unlocked isolated install rebuilds a clean synthetic project for every ranked
source. `osdk lock` does the same for graph generation, rewriting the manifest
and `.npmrc` and deleting any previous `package-lock.json` before each attempt.
That graph-only phase always uses `--package-lock-only --ignore-scripts`, so this
failover cannot replay lifecycle scripts. Replaying an existing native lock still
runs only once.

All npm-backed tools—across project, global, package, version, and scope—share
these osdk-owned paths:

```text
$OSDK_CACHE_DIR/npm/v1/cache
$OSDK_STORE_DIR/npm
```

The shared layout avoids redownloading the same package content while each real
project or controlled global install retains its own native lock.

## What `osdk.lock` guarantees

Project-aware `use` writes a compact npm metadata entry in the current
lock-schema-4 `osdk.lock`, containing the
package, resolved version, concrete installer, scope, exact Node version, and
the public options plus the native lock's kind, format, and SHA-256. The user lock
for global tools uses the same metadata-only model; npm global simply has no
native-lock identity.

::: warning Graph limitation
The metadata in `osdk.lock` does **not** itself capture or reconstruct the
transitive npm dependency graph. The installer's native lock remains the source
of that graph: the real project's `package-lock.json`, `npm-shrinkwrap.json`, or
`pnpm-lock.yaml`, or the pnpm lock retained in a controlled global install
directory. An npm global install has no dependency
lock, so its transitive selection is not reproducible from the user
`osdk.lock` alone.
:::

Commit `package.json`, the native project lock, `osdk.toml`, and `osdk.lock` for
a project workflow. Legacy lock-schema-2 graph sidecars remain readable for
compatibility, but current lock-schema-4 writes do not create a new sidecar or
embed its payload.

For an isolated copy installed from a schema 2 lock, `list`, `where` and
`uninstall` check the installed `package-lock.json` against its original
digest. A missing or modified lock makes that copy ineligible.

This lock schema is independent of `.osdk-install.json` schema 1: the install
identity selects local storage and lifecycle operations, while `osdk.lock` schema
4 records the schema-3-compatible npm options and replay metadata. `.osdk-tool.json` is legacy detection
metadata only.

For installer planning, metadata validation, native-prefix isolation, and the
activation safety checks, see [npm tool implementation](../../internals/npm-tools).

Isolated global npm/pnpm installs preserve `NODE_EXTRA_CA_CERTS` as an absolute file path. The additional trust roots do not disable TLS verification or import user npmrc files. Other custom TLS overrides remain subject to isolation checks; registry probes still require trusted HTTPS connections.

Project-isolated native npm installs also preserve NODE_EXTRA_CA_CERTS, resolving it before changing to the staging directory.
Synthetic projects read only the user's default `registry`, including `etc/npmrc`
under `NPM_CONFIG_PREFIX`, `npm_config_prefix` or `PREFIX`; explicit `GLOBALCONFIG`
takes precedence over prefix discovery. Scope-only, proxy, cafile,
strict-ssl and corresponding environment settings keep the original tool sources and
do not block installation. Registry exports from npm scripts or `osdk exec npm` are
not new user declarations. `[settings.precedence] npm="osdk"` with `[registries.npm] default`
overrides the native default; offline skips native preflight. An explicitly selected
default that cannot be used anonymously fails with an osdk configuration alternative.
`osdk source pin npm:<package> <id>` or `--source <id>` overrides native routing with
one explicit built-in/custom source. `source list` always shows manageable osdk sources;
unpin restores native selection. If switching to a pinned registry fails, the previous
installation remains intact.

`osdk exec --tool npm:... -- <command>` resolves the published command name from
the selected install inventory, even when its target has a different filename
(such as `prettier.cjs`). Explicit executable paths remain unchanged.
