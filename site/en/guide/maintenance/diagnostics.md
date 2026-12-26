# Diagnostics and Install Verification

`osdk doctor` reports the state of the environment. Add `--verify` to check install manifests and the files they list.

Plain `doctor` also reads legacy npm globals inside each Node version and lists
their names, versions and paths, including duplicates in the shared prefix.
Preview with the suggested `node migrate-packages --from VERSION --to-global`;
use `--keep-shared --package NAME` to keep the shared version, or
`--package NAME` alone to replace it with the Node copy.
Linked and aliased packages are marked for separate handling from their original
source rather than suggested for registry migration. Native or install-script
packages are retained by default; shared migration supports explicit
`--package NAME --allow-scripts`, followed by `--apply` after preview.
Diagnosis does not change packages or configuration.

Plain `doctor` also inspects the install-script policy and command targets of
existing global npm/pnpm packages, including global `npm:` tools that osdk
installed itself. The manager it inspects follows the same route as the shim: an
explicitly selected standalone npm/pnpm or a `System` execution source, otherwise
the npm bundled with the selected Node; an installed but unselected manager is
labeled only as a candidate. It lists packages that declare
`preinstall`/`install`/`postinstall` while the effective policy blocks them,
where that policy comes from, and any missing or clearly malformed bin target.
Policy, whether a script actually ran, and current artifacts are three separate
facts; execution history is usually unknown, so only what can be read now is
reported. `doctor` does not edit npmrc, does not run package scripts, and does
not change its exit code for these findings; an unreadable package or receipt is
marked unknown while the rest of the check continues. For remedies, see
[npm global install scripts](../tools/npm#when-global-install-scripts-are-blocked).

Diagnostics localize artifact states, policy reasons, and configuration sources. Package names, flags, and paths retain their original spelling.

## Diagnostics

```text
osdk doctor
osdk doctor --verify
osdk doctor --verify --tool TOOL
osdk config path
osdk config list
osdk config get KEY [-g]
osdk source list TOOL
osdk registry test [MANAGER]
```

| Command | Output |
| --- | --- |
| `doctor` | Platform, data/store/install directories, whether store and installs share a filesystem, shim path and PATH presence, backend IDs, and proxy state |
| `doctor --verify` | Also checks the tool and version in each manifest and re-hashes the listed files |
| `doctor --verify --tool` | The same check limited to one tool; a full pass reads every byte and takes minutes |
| `config path` | Config directory, user file, and current project configuration |
| `config list` | Selected effective settings/directories, registry, model environment, tools, and alias.tools |
| `source list` | Sources and pin for one backend/provider; `doctor` does not list mirrors |
| `registry test` | Anonymous npm-compatible registry probe and selection plan |
| `container doctor` | Read-only Docker/containerd selection plus a separate Buildx report |

Top-level `doctor` currently does not print `link_mode`; use `config list` to
inspect it. It is distinct from `container doctor`, which diagnoses native
container control planes.

The `doctor` proxy line needs a word of explanation. osdk's HTTP client reads a
proxy only from the environment (`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`, in
either case) and **never** from the Windows "system proxy" -- that is a WinINET
registry setting read by browsers and other desktop apps. So with the Windows
toggle on but no such variable set, your browser works while osdk times out;
`doctor` reports "Windows system proxy is ON but osdk ignores it" together with
the exact variable to set, and shows the environment proxy when one is present.
It diagnoses only and never silently adopts the system proxy, because that would
change where traffic goes. Any credentials embedded in a proxy value are
redacted before printing.

## Verifying installed files

osdk verifies bytes as they are downloaded, but until they are checked again
nothing notices when an install changes afterwards. Three things do that: a tool
that updates itself in place, a manual edit, and a half-restored backup or bit
rot. In each case osdk keeps reporting the version it installed while a
different binary actually runs.

`osdk doctor --verify` checks that `tool` and `version` in `.osdk-manifest.json`
match the installation. It reports discrepancies even if all recorded files
are intact. It also checks those files, so both kinds of changes appear in
the same report. Extra files such as runtime caches do not count as changes.

For installations made with `link_mode = "symlink"`, use the original absolute
store path. A link to a stored file passes only when it points directly to the
expected object in that store and the bytes match. A copy at a different
location cannot stand in for the object. Links supplied by the archive are
checked against their recorded targets.

New archive installs also track the download receipt, `.osdk-artifact.json`.
If it changed, went missing or became a link, use `osdk install --force TOOL@VERSION`
with the tool and version shown in the report. For older manifests that omit
the receipt, a clean report covers only the recorded files. Reinstall to
start tracking the receipt.

If a file replaces a directory, its listed children are reported as missing.
If the manifest lists the directory itself, it also shows a type change.
Verification continues with the remaining files and installations. Permission
errors when reading a listed file still stop verification.

```text
osdk doctor --verify
```

```text
  verifying installed files
  node@20.11.1 : no longer matches what osdk installed
    E:\osdk-data\data\installs\node\20.11.1
      node.exe: contents changed
  checked 9 install(s), 1 changed
  reinstall to restore (a plain install skips what is already there):
    osdk install --force node@20.11.1
```

File checks cover five kinds of drift: contents changed, missing, file type changed
(a file replaced by a link, or the reverse), a link that now points somewhere
else, and a zip symlink that was extracted as a plain file (`symlink extracted
as a plain file`). The last one is an extraction bug in osdk 0.0.9 and earlier:
on Linux the Android NDK's `clang` became a text file reading `clang-21`. The
manifest recorded that broken file, so only the original archive in the
download cache can reveal it; when the archive has been cleaned up there is
nothing to compare with and nothing is reported. `osdk install` runs the same
check before calling a version already installed, and reinstalls such an
install with a notice, without `--force`. Installs made before the manifest
existed are reported as unverifiable rather than silently passing.

This reads every file, so it is opt-in. Plain `osdk doctor` stays a fast
environment check, and nothing on the execution path hashes anything — running a
tool is not slowed down.

The cost is disk read speed, not hashing. A full pass over 11.6 GB across 32,463
files measured about 4.5 minutes, dominated by two NDKs and a system image.
Name the tool you actually suspect to keep it usable:

```text
osdk doctor --verify --tool node
```

`doctor --verify` checks each dynamic install identity separately. New PyPI installations record file hashes without relocating the virtual environment. Reinstall older installations with `--force` to establish their baseline; bytecode caches are excluded.

That same check took under a second. `--tool` requires `--verify`, and an
unknown name is rejected rather than silently checking nothing.

### Repairing what drifted

A plain `osdk install` treats an existing install as done and returns
immediately, so it will not repair one whose files changed. `--force` reinstalls
over it:

```text
osdk install --force node@20.11.1
```

`--force` reinstalls only the versions you name. It does not force a reinstall
of their dependencies.

For fixed archive tools such as Node, osdk prepares the replacement first.
A failed download, missing cache entry, checksum mismatch or extraction
error leaves the old installation in place. Commands can be briefly
unavailable during replacement. If post-install processing fails, osdk
tries to restore the old directory and reports the backup location if
that fails. It does not run every command in an archive to check it.

A hardlink or a symlink pointing directly to a CAS object shares its contents.
Editing the file in place through either link can damage the object and affect
other versions. During installation, osdk checks the hash before reusing an object.

On Unix, osdk verifies a replacement before swapping it into the store.
If the owner or group would change, or keeping the old permissions would grant
more read or write access than the new source allows, repair fails and leaves
the damaged object in place.

Restoring the old installation directory does not undo a completed CAS repair.
Even if the reinstall later fails, direct symlinks in the restored directory
can already point to the repaired content. Existing hardlinks still refer to
the damaged file.

Run `osdk doctor --verify` again and reinstall each affected version with
`--force`. Do not delete a shared object by hand.

### What this does not do

Verification is a snapshot, not a policy. It tells you an install no longer
matches what osdk put there; it cannot tell you whether the change was a
legitimate self-update or something hostile, because on disk the two are
identical. Tools that update themselves will keep reporting drift after every
update — for those, `--force` reinstalls the version osdk has pinned, which is
the point of pinning it.

Managed npm prefix updates refresh the integrity record only for a clean
`npmrc`. When the installer linked it to the store, osdk checks the target
and contents before replacing the link with a separate file. The shared
object stays intact. Existing edits and other damaged files still appear in
the report. Reinstall with `--force` to repair an incorrect older baseline.

System npm/pnpm diagnosis uses its native global directory and restored environment, separately from packages in the osdk shared directory. npm prefix follows CLI, environment and effective npmrc settings; pnpm uses PNPM_HOME or an explicit global-dir. If the directory cannot be determined, diagnosis gives a prefix/global-dir query instead.

npm 12 global installs have no native lockfile. `doctor` reuses sources verified by the npm shim during installation. Missing records or changed installed files produce an unknown-source result with inspection locations.
