# Windows npm launcher collision validation

The December 12, 2026 validation used Wine 11.15 (amd64 WoW64 on Linux)
and osdk built for `x86_64-pc-windows-gnu`. It used the Windows x64
Node.js 24.18.1 distribution with its bundled npm and npx 11.16.0 and
Corepack 0.35.0. The Node archive's SHA-256 was
`ec56b84a7551893ab2324ebdfdc4ab974a63b4781162600b68a1293cc3e53765`.

## Setup

1. Copy the Node distribution into the isolated install directory at
   `node/24.18.1`, mark it complete with `.osdk-complete`, and select
   `node = "24.18.1"` in the test project's `[tools]`. Set fresh osdk
   data, install, config, cache, and store directories, along with a fresh
   Wine prefix, home, and npm cache. Use a project path containing spaces
   and Chinese characters.
2. Use the bundled npm with `install --global --prefix <prefix> --offline
   --ignore-scripts --no-audit --no-fund`. Install a local test tarball
   providing `codex` 0.164.0 into the Node prefix and another providing
   `codex` 0.177.3 into the shared npm prefix. Install a second tarball
   in the shared prefix providing `parent-probe`. The `codex` fixtures
   print their package script path and version. npm generates the launchers.
3. Run `osdk reshim`. For each of `node`, `npm`, `npx`, and `corepack`,
   install one more tarball into the shared prefix exposing that name.
   Run the same JavaScript probe via the generated `node.cmd` and
   `parent-probe.cmd` shims. It starts a child `cmd.exe` to run
   `node --version`, `npm.cmd --version`, `npx.cmd --version`,
   `corepack.cmd --version`, and `codex.cmd` by name. Remove the shadow
   package before installing the next one.

## Results

| Name present in shared npm | Both shims' child Node | Both shims' child npm | Both shims' child codex |
| --- | --- | --- | --- |
| `node` | `v24.18.1` | `11.16.0` | `data\global\npm\codex.cmd`, version `0.177.3` |
| `npm` | `v24.18.1` | `11.16.0` | `data\global\npm\codex.cmd`, version `0.177.3` |
| `npx` | `v24.18.1` | `11.16.0` | `data\global\npm\codex.cmd`, version `0.177.3` |
| `corepack` | `v24.18.1` | `11.16.0` | `data\global\npm\codex.cmd`, version `0.177.3` |

The child also returned npx `11.16.0` and Corepack `0.35.0` in each
case. The legacy `codex` package and all three of its npm launchers
retained their SHA-256 digests throughout. Preparing the shims with
`reshim` wrote the bundled npm's shared prefix configuration.

For the `node` collision, placing the runtime cache on the Node install's
volume produced a hard link to `node.exe`. Repeating both shim entries with
the cache on a separate Wine drive backed by a separate filesystem
produced a distinct file with identical bytes and the same child command
results.

Replaying the fixture with the `792854b6` shim used the Node-local
`codex.cmd` and ran `0.164.0`. The current CLI generated the wrappers
for both runs. A separate negative control deliberately expected that
legacy path with the current shim and failed the path assertion for both
entries. The exit-code control returned 7.
