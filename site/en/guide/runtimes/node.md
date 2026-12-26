# Node.js

Configuration reference: [applicable tool_order sources](../config/tool-selection#node), [project source diagnostics](../config/tool-selection#inspect-sources), and [this tool’s selectors, managed variables and cache overrides](../config/tool-environment#node).

If you leave a Node project, existing `node`/`npm`/`npx` shims can use
the [original PATH](../config/tool-selection#unselected-shims) in a directory
with no declaration. A selected Node still supplies its bundled npm unless
there is an independent npm selection.

```bash
osdk install node@20
osdk install node@20.19.0 -o corepack=true
osdk lock node@20 -o arch=arm64
```

| Option | Values | Effect |
| --- | --- | --- |
| `arch` | `x64`, `arm64`, `x86`, `arm` | Select the Node artifact architecture; default is the host |
| `corepack` | `true|1|yes|on` or `false|0|no|off` | Run the target Node's `corepack enable --install-directory <node-bin>` |

When installing from an archive, including a locked or cached one, osdk checks
for a nonempty `node.exe` at the root on Windows or a nonempty `bin/node`
that the current user can execute on Unix. The check does not launch Node. If it fails,
the installation stays incomplete. Reusing an existing installation skips it.

Without an explicit `corepack` option, `[settings.node].corepack` applies and
defaults to `false`. Failure removes the incomplete installation. The Node shim
owns `node` and `corepack`; independent npm or the matching Node installation
provides coordinated npm/npx routing. The runtime environment supplies shared
`npm_config_cache` only when the user has not set it.

Bundled and independently managed npm default to `data/global/npm`, including
direct invocation without shell activation. Installing or reusing a version sets
this default; run `osdk reshim` after upgrading osdk to update existing installs.
This does not move old packages. User `.npmrc`, environment and `--prefix` retain
npm’s native precedence; shim execution additionally injects the managed
`npm_config_prefix`. After running original npm directly, use `osdk reshim` to
publish new commands.

`arch` can generate another architecture's lock section, but osdk has no
download-only cross-architecture mode; actual installation rejects a Node
artifact that cannot execute on the host. The other tools of the same resolution
go into that section too. One whose locally installed archive is built for the
host architecture is locked to its version alone, and the target machine picks
its own archive.

Node merges version indexes from every reachable source while retaining the
higher-ranked source's LTS metadata for duplicates. A responsive but stale
mirror therefore cannot hide a release present on a later source; the archive
download then verifies each `SHASUMS256.txt` candidate in the same order.

Node owns only `node` and an actually present `corepack`, not third-party commands
in the same directory. `reshim` neither moves nor deletes legacy packages. If
only a version-local copy exists, migrate it below before publishing a managed
shim. If the selected Node has no bundled `corepack`, its shim can run a
`corepack` installed with `npm install -g corepack@<version>` using that Node. When
there is no Node selection, the shim can use the host `corepack` on the
[original PATH](../config/tool-selection#unselected-shims).

Before migration, child processes of `node`, shim-launched global commands,
dynamic npm tools and `osdk exec --tool node@VERSION` find ordinary commands from
explicitly selected tools first, then from shared npm, and finally from legacy
copies in the selected Node directory. The selected Node's own `node`, `npm`,
`npx` and `corepack` retain priority over the same names in the shared prefix.
For example, with `node` and a newer `codex` in the shared prefix, children use
the selected Node and the shared `codex`.
`osdk exec --tool` publishes shims first and reports any publication conflict
before starting the child process.

## Move legacy Node-global packages into the shared prefix

`osdk doctor` lists legacy packages inside each Node version, their exact versions
and paths, and duplicates in the shared prefix. Preview first, then choose
which copy to keep:

```bash
osdk node migrate-packages --from 24.18.1 --to-global
osdk node migrate-packages --from 24.18.1 --to-global --keep-shared --package @openai/codex
osdk node migrate-packages --from 24.18.1 --to-global --package agentbuddy --allow-scripts
osdk node migrate-packages --from 24.18.1 --to-global --package agentbuddy --allow-scripts --apply
```

Choose either `--to-global` or `--to`. Repeat `--package NAME` to migrate only
selected source packages. Use `--keep-shared --package NAME` to retain the shared
version or `--package NAME` alone to replace it with the Node copy. Omit
`--apply` to preview. npm and Corepack themselves are excluded.

Keep-shared mode works for matching and differing versions. The shared copy
must provide every command declared by the old copy. Cleanup stops if another
package owns an old launcher or other links still point into the old package.
This mode does not run npm or lifecycle scripts and cannot be combined with
`--allow-scripts`. Pause other npm operations on both prefixes before applying.

Reinstallation skips packages with install scripts or gyp markers by default,
leaving their source copies intact. Add `--allow-scripts` to include them and enable
npm lifecycle scripts for the selected packages and their dependencies. This flag
requires `--to-global` and at least one `--package NAME`; `--apply` is still required
to execute. Linked and aliased source packages are excluded from registry reinstalls;
handle them from their original source.

Selected packages show “replaces shared” instead of asking for selection again.
The package list, target directory and script policy appear on separate lines.
`--apply` reports execution and completion without repeating preview instructions.

Apply reinstalls exact versions with scripts disabled by default, requiring an
available registry and suitable npm login configuration. When enabled, script
changes outside the shared prefix cannot be rolled back by migration. Do not run
concurrent global installs. Failed installation or artifact verification leaves both live copies
intact. Success removes the corresponding source packages and rebuilds shims;
copies in other Node versions need separate migration. Unselected shared local
package links and their launchers stay unchanged, including links whose directory
and manifest names differ. Command-name conflicts still block migration. If source
cleanup fails, the shared installation remains and the previous shared prefix
backup location is reported.

Node also supports global-package migration:

```text
osdk node migrate-packages --from VERSION --to VERSION [--apply]
```

```bash
# Plan only
osdk node migrate-packages --from 20.19.0 --to 22.17.0

# Apply the plan
osdk node migrate-packages --from 20.19.0 --to 22.17.0 --apply
```

Both versions must be installed, managed Node versions that contain npm. osdk
enumerates the source with `npm ls -g --depth=0 --json --long`, skips npm itself,
packages already present on the target, and packages declaring
`hasInstallScript=true` or `gypfile=true`. `--apply` installs exact versions.
If installation fails, osdk attempts to roll back by restoring overwritten files
and links from the local backup and removing packages and launchers added by the
migration. On Unix, it rolls back man-page links it can verify that npm wrote,
including links written by the npm 8 bundled with Node 16.
An unexplained change to an original man-page entry stops rollback.
After a successful rollback, `npm link` entries
still point to their original projects, and packages installed from local tarballs
keep their original files. If rollback also fails, check the backup path in the
error message.
Pause other global npm installs or uninstalls for either Node version during migration.

Even when system Node/npm is currently preferred, `reshim` updates defaults in
existing managed installations. It touches only osdk install directories, never
system Node/npm configuration.
