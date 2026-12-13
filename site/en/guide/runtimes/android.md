# Android SDK tools

Configuration reference: [applicable tool_order sources](../config/tool-selection#tool-order-reference), [project source diagnostics](../config/tool-selection#inspect-sources), and [this tool’s selectors, managed variables and cache overrides](../config/tool-environment#per-tool-environment).

This page covers managing Android SDK packages through osdk: the NDK,
platform-tools (`adb`, `fastboot`), build-tools, cmdline-tools, CMake, platforms
and more.

osdk parses Google's official repository manifest and downloads straight from
Google's servers. It does not proxy or re-host archives, which puts it in the
same position as the SDK Manager bundled with Android Studio.

## Tool names

Each package family maps to one backend, named `android-<family>`:

| Tool | Executables provided | Notes |
| --- | --- | --- |
| `android-platform-tools` | `adb`, `fastboot` | Single package; version is the revision |
| `android-ndk` | clang/lld toolchain | Side-by-side layout |
| `android-build-tools` | `aapt2`, `d8`, `apksigner`, `zipalign` | — |
| `android-cmdline-tools` | `avdmanager`, `lint`, `retrace` | — |
| `android-cmake` | `cmake` | Used by NDK builds |
| `android-platforms` | `android.jar` | Revisions read `android-37.2`; no executables |
| `android-emulator` | `emulator` | — |
| `android-sources` | — | Sources; no executables |
| `android-system-images` | — | Emulator disk images; no executables |

```bash
osdk list-remote android-platform-tools
osdk install android-platform-tools@37.0.1 -o accept-licenses=true
osdk exec -t android-platform-tools@37.0.1 -- adb version
```

`ndk-bundle` is deliberately excluded: it is the pre-side-by-side layout and
including it would only create ambiguity with `android-ndk`.

## The NDK is not a general cross compiler

`android-ndk` ships a full Clang, which makes it look like a toolchain for any
target. It is not: it provides a compiler plus sysroots **for Android only**. To
build for a Linux server, a bare-metal MCU or WebAssembly, install a toolchain
for that target instead.

The distinction is easy to miss, because the compiler accepts other targets and
even compiles code for them. Measured against `android-ndk@29.0.14206865`
(Clang 21), the NDK registers backends for aarch64, arm, riscv32/64, wasm32/64,
x86 and x86-64, and ships exactly five sysroots:

```text
aarch64-linux-android   arm-linux-androideabi   i686-linux-android
riscv64-linux-android   x86_64-linux-android
```

A translation unit that includes no libc header compiles for any target, which is
what makes the boundary look further away than it is:

```bash
# int main(void){ return 0; }
clang --target=x86_64-unknown-linux-gnu -c bare.c    # exit 0
clang --target=arm-none-eabi            -c bare.c    # exit 0
```

Include one libc header and the same targets fail immediately, during
compilation rather than at link time:

```bash
# #include <stdio.h>
clang --target=x86_64-unknown-linux-gnu -c libc.c
# fatal error: 'stdio.h' file not found        (exit 1)
```

Measured across `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
`x86_64-unknown-linux-musl`, `wasm32-wasi` and `arm-none-eabi`, every one fails
that way, while `aarch64-linux-android24` succeeds through to a linked
executable. The limit is the set of bundled sysroots, not the compiler's target
support: headers, libc and runtime exist for Android only.

To manage another C/C++ toolchain with osdk, the shortest path is
[Zig](./zig#zig-as-a-c-and-c-cross-compiler): `zig cc` bundles musl, several
glibc versions, mingw-w64 and wasi-libc, so `osdk install zig` alone covers the
targets above without any extra sysroot.

For a specific vendor toolchain instead, install it like any other tool --
through `github:`, `http:`, or a declarative plugin -- and use the plugin's
`[env]` table to export `CC`, `SYSROOT` and friends, because a compiler on `PATH`
is not enough for CMake or Autoconf to find it. See
[declarative backends](../tools/declarative-backends).

The plural `emulators` family is excluded as well, and it is not a spelling
variant of `android-emulator`. Measured against the live manifest, the two differ
in five ways: `emulators` is versioned side-by-side as `emulators;<build-id>`,
declares `emulator` itself as a dependency, ships a 273 MB Windows archive rather
than 421 MB, names its files `emulator_windows_x64-*` instead of
`emulator-windows_x64-*`, and exists only on the preview channel. It is an
incremental component layered on the singular package, so their version numbers
are not directly comparable.

## License agreements

Almost every Android package requires accepting a license agreement first. osdk
never accepts on your behalf; you must pass it explicitly:

| Option | Effect |
| --- | --- |
| `accept-licenses=true` | Accept every agreement involved in this request |
| `accept-license=<id>` | Accept only the named agreement; comma-separate several |

```bash
# Accept everything this request needs
osdk install android-ndk@29.0.14206865 -o accept-licenses=true

# Accept one specific agreement
osdk install android-ndk@29.0.14206865 -o accept-license=android-sdk-license
```

Accepting by id does **not** leak into other agreements: accepting
`android-sdk-license` is not accepting `android-sdk-preview-license`, so preview
packages still stop.

When nothing has been accepted, the install fails before any bytes are
downloaded, and the error itself names the command that would unblock it.

### Reviewing and exporting

```text
osdk android licenses show TOOL[@VERSION] [--digest-only]
osdk android licenses status
osdk android licenses export --sdk-root DIR
```

```bash
# Print the full agreement text and whether it is already accepted
osdk android licenses show android-ndk@29.0.14206865

# Just the id and digest
osdk android licenses show android-ndk@29.0.14206865 --digest-only

# Which agreements are recorded
osdk android licenses status

# Hand the records to Gradle
osdk android licenses export --sdk-root /path/to/sdk
```

Acceptance is recorded at `<installs>/android-sdk/licenses/<license id>`, whose
contents are the SHA-1 of the full agreement text — the same format the official
tooling and Gradle/AGP read. Point Gradle at the destination SDK to reuse the
exported acceptance records.

Export merges digests by license ID. It keeps the destination's existing
digests and appends only missing ones, ignoring ASCII case when comparing
digests. License files found only in the destination are left as they are. If
the destination SDK root or its `licenses/` directory points to the
corresponding managed directory, including through a directory link, osdk
reports that no export is needed.

The digest is always computed live from the **current** manifest. The fixed
hashes circulating in community guides and CI recipes are snapshots of older
agreement text and stop matching once Google revises the wording, so osdk does
not hard-code them. A consequence worth knowing: when the agreement text
changes, an older acceptance record no longer counts and consent is requested
again — which is what the official tooling does too.

### Lock files and teams

License acceptance is **not** written to `osdk.lock`. A lock file is committed
and replayed on other machines, so recording acceptance there would accept
Google's terms on a teammate's behalf. The lock therefore carries only the
artifact and its checksum, and each machine consents for itself:

```bash
# A teammate installing for the first time in a repo with a committed lock
osdk install                            # stops, and says consent is needed
osdk install -o accept-licenses=true    # consents, then installs the locked artifact
osdk install                            # fine from now on; consent is recorded locally
```

Passing only accept options still replays the lock, because consent does not
select an artifact. Mixing in something that does, such as `channel`, restores
the usual behaviour of bypassing the lock.

## Channels

The manifest sorts packages into stable, beta, dev and canary channels. By
default osdk resolves only among stable candidates, including broad prefixes such
as `@37`; a numerically newer revision on a higher channel is not selected
implicitly. In the current Emulator manifest, `android-emulator@37` resolves to
stable 37.2.12, while dev 37.3.2 participates only after an explicit
`channel=dev` opt-in:

```bash
osdk use android-emulator@37 -o accept-license=android-sdk-preview-license
osdk install android-emulator@37 -o channel=dev -o accept-license=android-sdk-preview-license
```

A non-stable channel must be selected explicitly. `channel=beta/dev/canary`
allows that channel plus every more stable one.

Channel and license are independent. Some packages sit on the stable channel yet
still carry the preview agreement, and those still require accepting
`android-sdk-preview-license`.

## Checksum strength

The Android manifest publishes only **SHA-1** per archive, with no stronger
digest available. That is weaker than every other osdk download source and is
treated as an explicit, source-scoped exception:

- osdk always verifies the SHA-1 the manifest declares; it never installs
  unverified.
- No other backend's requirements are relaxed; they still demand SHA-256 or
  better.
- The weakness is marked in the code so this digest is never mistaken for a
  collision-resistant one.

## Download sources

Google's official repository is the default, with one working public mirror
alongside it:

| Source | URL |
| --- | --- |
| `google` (official) | `https://dl.google.com/android/repository/` |
| `tencent` (mirror) | `https://mirrors.cloud.tencent.com/AndroidSDK/` |

The mirror serves a byte-identical manifest (matching SHA-256), so the SHA-1
values embedded in it remain valid there. Measured throughput from Google
directly was actually higher, so the mirror ranks below it; the effective order
is still decided dynamically by [source selection](../tools/github-releases).

## Shared command names

Two groups of duplicate names inside the Android SDK have explicit owners:

- `build-tools` and `cmdline-tools` both provide `d8`, `r8`, `retrace` and
  `resourceshrinker`. These R8 launchers resolve to `build-tools`, the copy an
  Android build invokes; commands unique to `cmdline-tools`, including
  `sdkmanager`, `avdmanager`, and `lint`, are still generated normally.
- `build-tools` and the NDK both provide `lld`. The NDK owns that name because it
  supplies the complete Clang/lld linker toolchain; the Build Tools launcher does
  not shadow it.

Any other duplicate name is still reported as a conflict for you to resolve.

## Choosing which shims to generate

Every executable a tool exposes gets a shim by default. Some SDKs are
genuinely large -- one NDK ships 172 executables, a clang wrapper per API
level -- but that is its real shape, and hiding them by default would break the
ordinary way of selecting a compiler, so narrowing is opt-in.

Exclude or restrict them in the config:

```toml
[settings.shims]
exclude = ["apkanalyzer", "*-clang"]
```

A non-empty `include` shims only matching names, and `exclude` is applied last,
so a broad include can be trimmed:

```toml
[settings.shims]
include = ["*"]
exclude = ["d8"]
```

::: warning A global `include` affects every tool
`include` is an **allowlist over every tool**. Writing `include = ["clang"]` to
narrow the NDK also takes the shims for `cargo`, `go` and `node` away. To narrow a
single tool, use the per-tool form below.
:::

Patterns accept `*` and `?` and ignore case. **Prefer scoping the setting to one
tool**, so the allowlist semantics cannot leak:

```toml
[settings.shims.tools."android-ndk"]
include = ["clang", "clang++", "llvm-strip"]   # affects only the NDK's commands
```

Qualifying a pattern with a backend in the global lists also narrows one tool
(equivalent for `exclude`, which only ever affects what it matches):

```toml
[settings.shims]
exclude = ["android-ndk:*"]
```

All three lists -- `include`, `exclude`, `expose` -- can be set per tool, and a
field left out inherits the global one. See
[Choosing which commands reach PATH](../basics/path-control)
for the full semantics.

Excluding a name only withholds the shim. The tool stays installed, remains on
PATH under an activated shell, and `osdk exec` still reaches it. Run
`osdk reshim` to apply a change, and `osdk config list` to see the current
values.

A command name shared by two families (above) goes to whichever family survives
the filter: exclude `android-build-tools` and `d8` comes from cmdline-tools
instead.

## Java runtime

Google's Android packages ship **no JDK**. `sdkmanager`, `avdmanager`, `d8`,
`lint` and friends are launchers around bundled jars -- 125 of them in
`cmdline-tools` alone -- with no `java` binary, so they exit immediately when no
JDK is visible.

osdk fills that in: when one of these tools runs and the environment has no
`JAVA_HOME`, it uses an osdk-managed JDK, preferring the version selected for
the current directory and otherwise the newest installed one.

```powershell
osdk install java
osdk install android-cmdline-tools -o accept-licenses=true
sdkmanager --version   # no activation, no manual JAVA_HOME
```

A `JAVA_HOME` **you** set is never replaced, so a system JDK still wins. One that
osdk's own shell activation exported does not count as your choice: it is a
snapshot taken for whichever directory the last prompt saw, so it is recomputed
for the current directory rather than allowed to let one project's JDK silently
drive another project's build. The two are told apart through
`OSDK_MANAGED_ENV`, which activation maintains itself -- a variable listed there
is osdk's output, anything else is yours.

With no managed JDK installed the tool reports its own missing-JDK error; install
`java` to fix it.

The same applies to `maven`, `gradle` and `kotlin`.

## Environment variables

| Tool | Exported |
| --- | --- |
| `android-ndk` | `ANDROID_NDK_ROOT`, `ANDROID_NDK_HOME` |
| `android-emulator`, `android-cmdline-tools` | `ANDROID_SDK_ROOT`, `ANDROID_HOME`, `ANDROID_AVD_HOME` |
| Other Android packages | `ANDROID_SDK_ROOT`, `ANDROID_HOME` |

Both point at the shared SDK root that holds the license records, not at an
individual package directory, so tools like Gradle can reuse your acceptance.

`ANDROID_AVD_HOME` is exported only for the two packages that ship an AVD-aware
tool: `emulator` boots a device by name, and `cmdline-tools` carries `avdmanager`,
which lists and deletes them. osdk keeps AVDs in `<data>/avd`, and measured
against emulator 37.1.11 and cmdline-tools 23.0 both search only
`$ANDROID_AVD_HOME`, `$ANDROID_SDK_HOME\avd` and `$HOME\.android\avd` -- the
emulator prints that order itself when it fails -- so `<data>/avd` is not among
them. Without the name exported, `osdk android avd list` showed devices that
`emulator -avd <name>` rejected with `Unknown AVD name`, while `-list-avds` listed
unrelated devices from `~/.android/avd` instead, making the failure look like a
mistyped name rather than an unsearched directory.

If you set `ANDROID_AVD_HOME` yourself and it points elsewhere, osdk respects that
explicit choice but warns, because devices it creates will not be found there
either.

Both names are exported because the ecosystem does not agree on one, and the
disagreement is not merely historical: Google's current `android` CLI reads
`ANDROID_HOME` and ignores `ANDROID_SDK_ROOT` entirely, the reverse of the
migration Google once announced, while the emulator and the JVM tools prefer
`ANDROID_SDK_ROOT`. Measured against `android` 1.0.15985488: with only
`ANDROID_SDK_ROOT` set, `android info` reported the stock
`%LOCALAPPDATA%\Android\Sdk` rather than osdk's root -- a managed tool silently
reading an unmanaged SDK. Its own `--sdk` flag outranks both.

## System images and dependency resolution

Emulator system images are published outside the main manifest, in per-vendor
sub-sites. osdk merges them into one family so a single command lists everything:

```bash
# 263 versions across five sub-sites: default, google_apis,
# google_apis_playstore, android-tv and android-wear
osdk list-remote android-system-images

osdk install "android-system-images@android-35;google_apis;x86_64" \
  -o accept-licenses=true
```

The sub-site manifests are only fetched for this family. Adding six requests to
every `osdk install adb` would be a poor trade for a list nothing else reads.

Archive URLs inside a sub-site manifest are relative to that manifest's own
directory, and two sub-sites can publish the same file name — an
`x86_64-35_r09.zip` exists under more than one vendor. osdk rewrites every URL to
be root-relative while parsing, so a package can never be fetched from the wrong
vendor's directory.

### Dependencies

Unlike the main manifest, where only three preview packages declare a dependency,
dependencies are the norm here: every one of the 56 declarations in the
`google_apis` manifest names `emulator`, most with a minimum revision. osdk
resolves that closure and installs what is missing, so asking for an image gives
you a working emulator.

Two rules exist because of what the real data does:

- **The license gate covers dependencies.** Sub-sites reference eight agreements
  the main manifest never mentions, including `intel-android-sysimage-license`
  and `android-googletv-license`. Consenting to the image's own agreement cannot
  imply consent to a vendor agreement you were never shown.
- **A dependency resolves on the stable channel.** `emulator` is published twice,
  and the preview build carries the higher revision. Following "newest" would
  install a preview to satisfy a package the user never named, and the install
  would then fail its own channel check.

An edge pointing at a family osdk does not curate is skipped with a warning
rather than failing the install: a manifest edge is not a reason to refuse a
package that is otherwise installable.

### Directory layout

Google's tools require one shared SDK directory, while osdk installs each package
into its own versioned directory. Both hold at once: the payload stays where osdk
put it, and a directory link publishes it at the path the Android tools expect —
`system-images/android-35/google_apis/x86_64`, `platform-tools`, `emulator`, and
so on. Nothing is copied, so a 3.5 GB image is stored once.

On Windows the link is an NTFS junction rather than a symlink, because a symlink
needs Developer Mode or elevation while a junction needs neither, and the Android
tools only ever traverse it. On Linux and macOS it is an ordinary symlink.

The difference is confined to two places, both verified on real Linux:

- **Detecting a link.** A junction is not reported by `is_symlink()`, so Windows
  also checks the reparse-point attribute; elsewhere `is_symlink()` is enough.
- **Removing one.** `remove_dir` unlinks a junction, but on unix a symlink needs
  `remove_file` — `rmdir` fails there with `ENOTDIR`. osdk tries the first and
  falls back to the second, so one code path covers both.

Everything the uninstall and prune logic relies on behaves the same either way: a
link to a directory is distinguishable from a real directory; deleting the target
leaves the link present but unresolvable, which is how a dangling entry is found;
creating a link onto an occupied path fails rather than clobbering it (`EEXIST` on
unix); and pruning stops at the first non-empty directory.

If a real directory already occupies the target path — most often a package that
Google's own `sdkmanager` installed — osdk leaves it alone and warns. Taking that
path over would mean deleting data osdk never owned.

### Checking the bridge on Linux and macOS

`scripts/android-sdk-root-smoke.sh` runs the whole cycle — install, link,
uninstall, prune — against a throwaway `OSDK_*` root, so your own installation is
untouched:

```bash
cargo build --release
./scripts/android-sdk-root-smoke.sh
```

It reports one line per assertion and exits non-zero on the first failure. Set
`OSDK_BIN` to test a binary somewhere other than `target/`.

One caveat worth stating plainly: this script has been syntax-checked on Linux and
its logic mirrored against the Windows binary, but it has not yet been run
end-to-end on a unix host. If it fails, suspect the script before the bridge.

### Revision spelling for `platforms` and `sources`

Both families are addressed as `platforms;android-37.2`, so their revisions carry
an `android-` prefix that is a namespace rather than a version segment. Two
consequences worth knowing, because both were bugs found by installing them for
the first time:

- `latest` resolves to the newest **stable** API level. Codenames such as
  `android-CANARY` and `android-UpsideDownCake` are future releases with no
  assigned number, so they sort below every numbered release rather than above it.
  Ask for one by name if you want it.
- Being a preview is **not** something `<channelRef>` tells you. Google publishes
  `android-37.2-beta3` and `android-CANARY` on `channel-0`, the stable channel,
  with the same licence as a finished platform. osdk therefore reads
  `<codename>` and `<beta-api-level>` from `<type-details>`, which is what
  actually marks them, and the default `prerelease = if-explicit` policy keeps
  them out of `latest`.
- `android-36` and `android-36.1` are **different API levels**, and the names do
  not say so. `osdk list-remote` annotates each candidate with the API level it
  declares, and `=` pins one verbatim with no fallback:

  ```bash
  osdk list-remote android-platforms
  # android-36-ext19 (API 36x)   <- side-by-side extension, ExtensionLevel 19
  # android-36 (API 36)
  # android-36.1 (API 36.1)

  osdk install "android-platforms@=android-36"   # exactly API 36
  ```

  A bare numeric selector such as `36` or `36.0` matches nothing here: every
  identifier in this family carries the `android-` namespace, and Google
  publishes no `android-36.0` at all.
- Extension levels (`android-35-ext15`) sort between their own level and the
  next, and a beta (`android-37.2-beta1`) sorts below the release it precedes.

The layout keeps the revision as-is: `platforms/android-37.2/android.jar`, which
is where Gradle and Google's tools look.

#### The name is not the API level -- pin it with `=`

The number in a package name is not always its API level, which bites when you
are fixing `compileSdk`:

| Package | Actual API level |
| --- | --- |
| `android-36` | 36 |
| `android-36.1` | 36.1 |
| `android-36-ext19` | 36x (a side-by-side extension at ExtensionLevel 19) |

Writing `android-platforms = "android-36"` is a **prefix** request, which by
definition may match a newer package sharing that prefix. An exact identifier now
wins, so it does select the package literally called `android-36`; but when the
project means "this one, with no fallback", pin it verbatim with a leading `=`:

```toml
[tools]
android-platforms = "=android-36"
```

`=` works for every family (see [Version resolution](../../internals/resolution)):
it requires a character-for-character match among the published versions and fails
to resolve rather than falling back to a looser tier. `osdk list-remote
android-platforms` prints the resolved API level on each line, so you can check
before committing a pin.

In a project, a bare query and activation use the same selection: only when the
current-platform lock entry matches the current project declaration do they
look up the complete package name recorded by the lock, such as `android-36`:

```bash
osdk where android-platforms
```

After removing `android-36`, the bare query reports it missing even if
`android-36.1` is still installed. Keep the `=` when explicitly querying a
character-for-character package name too:

```bash
osdk where 'android-platforms@=android-36'
```

`osdk where android-platforms@android-36` remains a prefix query; when
`android-36` is missing, it can return an installed `android-36.1` instead.

#### Previews are not identified by channel

Google publishes the platform families' previews **on the stable channel**:
`platforms;android-37.2-beta3`, `platforms;android-CANARY` and their system images
all carry `channelRef channel-0`, exactly like the finished
`platforms;android-36`. osdk therefore does not use the channel to detect a
preview; it consults the `codename` / `beta-api-level` in `<type-details>`, the
channel, and a pre-release tag in the version tail (`-rcN`, `-betaN`, ...)
together.

This matters for `latest`: under the default `prerelease = if-explicit` policy,
judging by channel alone makes `android-system-images`'s `latest` resolve to a
2.4 GB preview image such as `android-37.2-beta3`. Ask for a preview by name, or
pin it with `=`.

### The emulator's SDK root check

The emulator decides whether a directory is a usable SDK root by looking for a
`platform-tools` child, and nothing else. It checks `ANDROID_HOME`, then
`ANDROID_SDK_ROOT`, then walks up from its own location, rejecting every
candidate that lacks it and ending in `FATAL | Broken AVD system path`.

A root holding only `emulator` and `system-images` is therefore still invalid.
Install platform-tools before creating an AVD:

```bash
osdk install android-platform-tools -o accept-licenses=true
```

osdk warns at install time when the shared root is not yet valid, because the
emulator's own error names the root rather than the missing piece.

### Mirrors

Images are large, so a mirror looks appealing. Measured throughput says
otherwise: the Tencent mirror served byte-identical archives at 4.38 MB/s against
Google's 5.54 MB/s, an 0.79x speed-up. The existing source order already prefers
the faster path, so no image-specific handling was added.

One caveat worth knowing: the mirror does not carry beta images. A missing
`x86_64-ps16k-37.2_r04.zip` reflects that gap, not a broken mirror — its copies of
both the main and sub-site manifests hash identically to Google's.

## Virtual devices

`osdk android avd` creates, lists and deletes AVDs:

```bash
osdk android avd create pixel-35 --image "android-35;google_apis;x86_64"
osdk android avd create small --image "android-35;google_apis;x86_64" \
  --data-size 4G --sdcard-size 256M
osdk android avd list
osdk android avd delete pixel-35
```

`list` reports whether each device's system image is still present, because an
AVD whose image was uninstalled looks intact until the emulator dies on it.

### Why not avdmanager

`avdmanager` cannot drive an osdk-managed SDK root. Measured against
cmdline-tools 23.0.0:

- It locates the SDK by canonicalising its own jar path and walking up three
  levels. osdk exposes `cmdline-tools/latest` as a directory link into the
  versioned install, so the walk resolves *through* the link and lands one level
  above the real root. Every package is then reported as being in an
  "inconsistent location".
- `ANDROID_SDK_ROOT` and `ANDROID_HOME` do not override that, and `create avd`
  rejects `--sdk_root` outright — its only global flags are `-s` and `-v`.
- Even where it succeeds, it writes a **relative** `image.sysdir.1`
  (`system-images\android-35\google_apis\x86_64\`) that resolves against the root
  it derived, which is the wrong directory here.

There is therefore no flag and no environment variable that makes it agree with
this layout. osdk writes the two files it would have written — `config.ini` and
the `<name>.ini` pointer — using hardware defaults taken from a `config.ini`
avdmanager itself produced, with an absolute image path substituted.

### The path must be absolute and free of `%`

The emulator performs `%VAR%` environment expansion on `image.sysdir.1`. osdk's
versioned install directories are percent-encoded, so passing one produced

```text
WARNING | Environment variable 61 is not set
WARNING | ...~v1~6E72692D35676F6C5F7073783636%34\ is not a valid directory.
FATAL   | Broken AVD system path.
```

— every hex pair expanded to nothing. So the value is written as the bridged path
under the SDK root, which is both absolute and `%`-free. `create` refuses a path
containing `%` rather than emitting a config that fails later inside the
emulator.

### What the links are, and what happens when a package goes away

osdk installs each family into its own versioned directory
(`installs/android-ndk/27.3.13750724/`), but Google's tools do not ask a manager
what is installed — they walk a fixed layout and expect `platform-tools/`,
`emulator/`, `ndk/<version>/` and `system-images/<api>/<tag>/<abi>/` to be
siblings under one root. The emulator reports `Broken AVD system path` otherwise.

Rather than abandon per-family versioning or store gigabytes twice, osdk links
the real directory into the layout those tools expect: a **junction** on Windows
(a symlink there needs Developer Mode or elevation; a junction needs neither, and
these tools only ever traverse it), a symlink elsewhere. The payload is stored
once; the SDK root is a view of it.

`osdk uninstall` removes the link before the payload, and prunes any scaffolding
directory the removal empties. The order matters: delete the payload first and
the link becomes dangling, and a dangling junction still answers *yes* to the
existence checks the emulator, `avdmanager` and Gradle's `sdk.dir` make — so the
package looks installed and fails deeper in, with an error pointing at the SDK
rather than at the uninstall.

Uninstall removes only the entry **the version being removed owns**.
`platform-tools` and `emulator` share one fixed directory name in the SDK root,
and with several versions installed it points at the last one installed.
Uninstalling an older version leaves the entry alone when it still points at
another installed version, so `adb` under the SDK root keeps running; only
uninstalling the version the entry points at clears it. A real directory, and an
entry pointing outside osdk's install directories, are likewise left in place.

A real directory osdk did not create is never removed by either path; it is
reported instead, since it is either `sdkmanager`'s own copy or your data.

For links left by an older osdk, or by a package deleted outside osdk:

```bash
osdk android sdk-root show     # reports dangling links, changes nothing
osdk android sdk-root repair   # removes them, and rebuilds what is missing
```

## The package index Google's tools read

Google's tools do not ask a manager what is installed: they walk the SDK root and
parse a `package.xml` inside each package directory. A package osdk installed is
otherwise invisible to them even though the layout is correct — `avdmanager`
answers `Package path is not valid` and lists nothing, while `sdkmanager` shows
the same package happily, because sdkmanager is satisfied by `source.properties`
and avdmanager is not.

osdk writes that file on install. Everything in it comes from the
`source.properties` shipped inside the archive, and a field that is absent is
omitted rather than defaulted: a wrong api level or abi would make avdmanager
offer an AVD that cannot boot. Two schema shapes are emitted —
`genericDetailsType` for tools, and `sysImgDetailsType` for system images, which
carries the api level, tag, vendor and abi an AVD is matched against.

For packages installed by an earlier osdk:

```bash
osdk android sdk-root show     # what is bridged, and what is indexed
osdk android sdk-root repair   # rewrite the index, and re-check the links
```

`repair` deliberately works offline: everything the index needs is already on
disk, and re-downloading gigabytes to regain a small XML file would be an absurd
remedy.
