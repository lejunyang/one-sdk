#!/usr/bin/env python3
"""Real regression for conda metapackage component commands.

A requested conda package that installs no commands of its own (``mysql`` owns
41 non-bin files) must publish the commands its direct same-family components
own (``mysql-server``/``mysql-client`` -> ``mysqld``/``mysql``/``mysqladmin``).
The trigger is the requested package's own command set being empty, not an empty
``paths.json``; the components are read from the solved main package's direct
``depends`` only, so a transitive or differently-named dependency never
qualifies. ``conda:postgresql`` already ships commands and must not be widened.

The sample installs the real conda-forge packages (network required, no sudo)
into throwaway HOME/OSDK/ecosystem directories, one isolated root per group, and
asserts the behaviour through the real shim chain and ``osdk exec``:

* ``mysql``       -- ``use -g conda:mysql@8.0``, reshim, PATH lookup and
  ``--version`` of ``mysqld``/``mysql``/``mysqladmin`` (all 8.0.33),
  ``exec -t`` for each, and the missing-``--tool`` correction. ``openssl``,
  ``zstd`` and ``protoc`` stay withheld.
* ``postgresql``  -- ``use -g conda:postgresql@16.16``; the published set is
  unchanged (33 commands) and the four tools report 16.16. Versions only, no
  database is started.
* ``fixture``     -- serves a fourteen-package channel over loopback and drives
  the real ``osdk`` and the real ``osdk-shim``: a main package whose only
  ``bin`` entry is a 0644 ``README`` must publish its direct component's ``metacmd``;
  the component extracts first in a second family; a control whose main ships a
  real 0755 command keeps the component withheld. A matched main package or
  direct component without ``info/paths.json`` has known empty ownership and
  never inherits another package's record; both extraction orders are covered.
  A component with a record still publishes its own command. The generated shim
  is executed directly and its output must equal the owning prefix's own binary.
  Per-tool ``expose`` and ``exclude`` are driven through the real CLI.
* ``legacy``      -- installs ``conda:mysql`` with the released 0.0.15 binary
  (the pre-fix version), sets per-tool ``expose``/``exclude``, swaps in the
  reviewed binary and shows the old manifest still withholds the components.
  A minimal ``osdk install --force`` then rewrites the same prefix: the record
  gains ``mysqld``/``mysql``/``mysqladmin``, ``expose`` survives, ``exclude``
  still wins, and ``doctor --verify`` reports no drift. Opt in with
  ``--group legacy``; ``--legacy-osdk``/``--legacy-shim`` use a local baseline.
* ``legacy-scope`` -- installs globally with non-empty ``channels``/``with``,
  declares the same tool in a project with a different ``with``, and shows the
  shorthand reinstall lands in another prefix. Carrying the original options
  explicitly reuses the original prefix and keeps them, while the project's
  prefix is untouched.

``--expect fixed`` asserts the corrected contract; ``--expect broken`` asserts
the pre-fix behaviour so the same script can show the baseline commit failing
the fixed expectation. ``--self-test`` proves the recorder captures a command
that exits 7 and a deliberately false assertion.

Every command's real exit code, stdout, stderr and timeout are written under
``--artifacts``, together with the config, the install manifest, the ownership
record and the actual shim targets.
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import io
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request
from pathlib import Path

# The 33 commands ``conda:postgresql@16.16`` publishes. The set is unchanged by
# the component rule because the package already has commands of its own.
POSTGRES_PUBLISHED = {
    "clusterdb",
    "createdb",
    "createuser",
    "dropdb",
    "dropuser",
    "ecpg",
    "initdb",
    "oid2name",
    "pg_amcheck",
    "pg_archivecleanup",
    "pg_basebackup",
    "pg_checksums",
    "pg_controldata",
    "pg_ctl",
    "pg_dump",
    "pg_dumpall",
    "pg_isready",
    "pg_receivewal",
    "pg_recvlogical",
    "pg_resetwal",
    "pg_restore",
    "pg_rewind",
    "pg_test_fsync",
    "pg_test_timing",
    "pg_upgrade",
    "pg_verifybackup",
    "pg_waldump",
    "pgbench",
    "postgres",
    "psql",
    "reindexdb",
    "vacuumdb",
    "vacuumlo",
}

MYSQL_EXPECTED = ["mysqld", "mysql", "mysqladmin"]
MYSQL_VERSION = "8.0.33"
POSTGRES_VERSION = "16.16"
# Tools from mysql's dependency closure that must never be published by default.
MYSQL_WITHHELD = ["openssl", "zstd", "protoc"]

# The local channel the fixture group serves over loopback. It is deliberately
# offline: the unit tests already cover the same archive shapes, but this group
# has to prove the *consumption* chain, and a real conda-forge solve would make
# the fixture depend on the network and on the exact packages upstream ships
# today.
FIXTURE_VERSION = "1.0.0"

# The released pre-fix binary used by the legacy group. 0.0.15 is the version
# that shipped the metapackage defect; its install identity and prefix layout
# are byte-identical to the reviewed code, so a reinstall updates the same
# prefix instead of creating a second one. The checksum makes the fixture
# reproducible and fails closed if the asset is replaced.
LEGACY_RELEASE_VERSION = "0.0.15"
LEGACY_RELEASE_TARGET = "x86_64-unknown-linux-gnu"
LEGACY_RELEASE_URL = (
    f"https://github.com/lejunyang/one-sdk/releases/download/"
    f"v{LEGACY_RELEASE_VERSION}/osdk-{LEGACY_RELEASE_TARGET}.tar.gz"
)
LEGACY_RELEASE_SHA256 = (
    "adfa8f017a9e73f31f6c2933c8035151a6b2813be519702daab181c1ed607aab"
)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def run(cmd, env, cwd=None, timeout=None):
    started = time.time()
    try:
        completed = subprocess.run(
            cmd,
            env=env,
            cwd=cwd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
        return (
            completed.returncode,
            completed.stdout,
            completed.stderr,
            time.time() - started,
            False,
        )
    except subprocess.TimeoutExpired as expired:
        return (
            None,
            (expired.stdout or "").decode() if isinstance(expired.stdout, bytes) else (expired.stdout or ""),
            (expired.stderr or "").decode() if isinstance(expired.stderr, bytes) else (expired.stderr or ""),
            time.time() - started,
            True,
        )
    except OSError as error:
        # A probe may deliberately move a shim aside; the missing executable is
        # the observation, not a harness crash. Shell convention is 127.
        return (127, "", f"{error}\n", time.time() - started, False)


class Recorder:
    """Run commands and keep every byte of their result on disk."""

    def __init__(self, label: str, artifacts: Path) -> None:
        self.label = label
        self.artifacts = artifacts
        self.lines: list[str] = []
        self.failures = 0

    def note(self, text: str) -> None:
        print(text)
        self.lines.append(text)

    def command(self, label: str, cmd, env, cwd=None, timeout=120):
        directory = self.artifacts / label
        directory.mkdir(parents=True, exist_ok=True)
        rc, out, err, elapsed, timed_out = run(cmd, env, cwd=cwd, timeout=timeout)
        (directory / "stdout.txt").write_text(out)
        (directory / "stderr.txt").write_text(err)
        (directory / "rc.txt").write_text(f"{rc}\n")
        env_lines = "\n".join(
            f"env[{key}]={value}" for key, value in sorted(env.items())
        )
        (directory / "meta.txt").write_text(
            f"argv={cmd!r}\n"
            f"cwd={cwd}\n"
            f"timeout={timeout}\n"
            f"timed_out={timed_out}\n"
            f"elapsed={elapsed:.3f}s\n"
            f"--- env ---\n{env_lines}\n"
        )
        self.note(f"\n$ {' '.join(str(part) for part in cmd)}")
        self.note(f"[rc={rc} timed_out={timed_out} {elapsed:.2f}s]")
        if out:
            self.note(out.rstrip())
        if err:
            self.note("--- stderr ---")
            self.note(err.rstrip())
        return rc, out, err, timed_out

    def check(self, label: str, ok: bool, detail: str = "") -> None:
        status = "ok  " if ok else "FAIL"
        suffix = f" ({detail})" if detail else ""
        self.note(f"  [{status}] {self.label}: {label}{suffix}")
        if not ok:
            self.failures += 1

    def flush(self) -> None:
        self.artifacts.mkdir(parents=True, exist_ok=True)
        (self.artifacts / f"{self.label}.log").write_text("\n".join(self.lines) + "\n")


def environment(root: Path) -> dict[str, str]:
    """A fully isolated environment, built from scratch rather than inherited."""
    home = root / "home"
    dirs = {
        "HOME": home,
        "XDG_CONFIG_HOME": home / ".config",
        "XDG_CACHE_HOME": home / ".cache",
        "XDG_DATA_HOME": home / ".local/share",
        "XDG_STATE_HOME": home / ".local/state",
        "OSDK_CONFIG_DIR": root / "osdk/config",
        "OSDK_DATA_DIR": root / "osdk/data",
        "OSDK_CACHE_DIR": root / "osdk/cache",
        "OSDK_STORE_DIR": root / "osdk/store",
        "OSDK_INSTALL_DIR": root / "osdk/installs",
        "CARGO_HOME": root / "cargo",
        "RUSTUP_HOME": root / "rustup",
        "CARGO_TARGET_DIR": root / "target",
        "TMPDIR": root / "tmp",
        "CONDA_PKGS_DIRS": root / "conda-pkgs",
    }
    for path in dirs.values():
        path.mkdir(parents=True, exist_ok=True)
    (root / "work").mkdir(parents=True, exist_ok=True)
    env = {key: str(value) for key, value in dirs.items()}
    env.update(
        {
            "PATH": f"{root / 'bin'}:/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
            "NO_COLOR": "1",
            "OSDK_YES": "true",
        }
    )
    return env


def install_binaries(root: Path, osdk: Path, shim: Path) -> None:
    """Read-only copies, so the shims point into this group's own state."""
    target = root / "bin"
    target.mkdir(parents=True, exist_ok=True)
    for source, name in ((osdk, "osdk"), (shim, "osdk-shim")):
        destination = target / name
        shutil.copyfile(source, destination)
        destination.chmod(0o555)


def install_binary(root: Path, source: Path, name: str) -> None:
    """Copy one binary into ``root/bin``, replacing a previous one.

    The legacy group swaps the reviewed binaries over the baseline ones in the
    same ``bin`` directory, which is what the shims were generated against.
    """
    target = root / "bin"
    target.mkdir(parents=True, exist_ok=True)
    destination = target / name
    # Installed copies are read-only (0o555) so an accidental in-place write
    # fails loudly; a deliberate swap removes the old file first.
    if destination.exists() or destination.is_symlink():
        destination.unlink()
    shutil.copyfile(source, destination)
    destination.chmod(0o555)


def ensure_legacy_binaries(root: Path) -> tuple[Path, Path]:
    """Download and verify the pinned pre-fix release into ``root/legacy``.

    The legacy group needs a binary from before the component rule to create an
    old-style install. 0.0.15 is that release, and its identity is unchanged by
    the fix, so the reinstall lands in the same prefix. A caller can pass
    ``--legacy-osdk``/``--legacy-shim`` to use a locally built baseline instead.
    """
    machine = platform.machine()
    if machine not in ("x86_64", "AMD64"):
        raise SystemExit(
            f"the pinned legacy release is {LEGACY_RELEASE_TARGET}; "
            f"this host is {machine}. Pass --legacy-osdk/--legacy-shim."
        )
    destination = root / "legacy"
    destination.mkdir(parents=True, exist_ok=True)
    archive = destination / f"osdk-{LEGACY_RELEASE_TARGET}.tar.gz"
    if not archive.exists():
        with urllib.request.urlopen(LEGACY_RELEASE_URL, timeout=180) as response:
            archive.write_bytes(response.read())
    digest = sha256(archive)
    if digest != LEGACY_RELEASE_SHA256:
        raise SystemExit(
            f"legacy release checksum mismatch: {digest} != {LEGACY_RELEASE_SHA256}"
        )
    with tarfile.open(archive) as bundle:
        try:
            bundle.extractall(destination, filter="data")
        except TypeError:  # Python < 3.12 has no extraction filter argument.
            bundle.extractall(destination)
    osdk = destination / "osdk"
    shim = destination / "osdk-shim"
    for binary in (osdk, shim):
        if not binary.is_file():
            raise SystemExit(f"the legacy release did not contain {binary.name}")
        binary.chmod(0o555)
    return osdk, shim


def parse_bins(stdout: str) -> tuple[list[str], list[str], str | None]:
    published: list[str] = []
    withheld: list[str] = []
    hint = None
    for line in stdout.splitlines():
        stripped = line.strip()
        if stripped.startswith("published (") and "):" in stripped:
            names = stripped.split("):", 1)[1].strip()
            published = [name.strip() for name in names.split(",") if name.strip()]
        elif stripped.startswith("withheld (") and "):" in stripped:
            names = stripped.split("):", 1)[1].strip()
            withheld = [name.strip() for name in names.split(",") if name.strip()]
        elif "expose one with" in stripped:
            hint = stripped
    return published, withheld, hint


def find_prefix(root: Path, tool: str) -> Path | None:
    """Return the installed prefix for ``tool`` without recording anything."""
    installs = root / "osdk/installs/conda" / tool
    prefixes = sorted(path for path in installs.glob("*/*") if path.is_dir())
    return prefixes[-1] if prefixes else None


def fixture_package(
    channel: Path,
    records: dict,
    name: str,
    depends: list[str],
    files: list[tuple[str, bytes, int]],
    include_paths: bool = True,
) -> None:
    """Write one ``.tar.bz2`` conda package with its own ``info/paths.json``.

    ``include_paths=False`` models a package that was *seen* but shipped no
    paths record. The install-time capture reads ``info/paths.json`` from each
    verified archive, so a package that omits it must be recorded as ``Known(empty)``
    rather than falling back to the whole prefix.
    """
    record = {
        "name": name,
        "version": FIXTURE_VERSION,
        "build": "0",
        "build_number": 0,
        "subdir": "linux-64",
        "depends": depends,
        "timestamp": 1790000000000,
    }
    filename = f"{name}-{FIXTURE_VERSION}-0.tar.bz2"
    destination = channel / filename
    entries = list(files)
    entries.append(("info/index.json", json.dumps(record).encode(), 0o644))
    if include_paths:
        entries.append(
            (
                "info/paths.json",
                json.dumps(
                    {
                        "paths_version": 1,
                        "paths": [
                            {
                                "_path": path,
                                "path_type": "hardlink",
                                "sha256": hashlib.sha256(data).hexdigest(),
                                "size_in_bytes": len(data),
                            }
                            for path, data, _ in files
                        ],
                    }
                ).encode(),
                0o644,
            )
        )
    with tarfile.open(destination, "w:bz2") as archive:
        for path, data, mode in entries:
            info = tarfile.TarInfo(path)
            info.mode = mode
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    body = destination.read_bytes()
    record.update(
        sha256=hashlib.sha256(body).hexdigest(),
        md5=hashlib.md5(body).hexdigest(),
        size=len(body),
    )
    records[filename] = record


def build_fixture_channel(root: Path) -> Path:
    """Build the offline channel the fixture group serves.

    Every package is deliberately small, but the closure exercises the whole
    rule at once: a main package that owns a non-executable ``bin/README``, a
    direct same-prefix component, a transitive same-prefix package, a
    non-prefix dependency that also drops a same-named ``reviewmeta`` program,
    a control whose main has a real command, main and direct component packages
    with no ``info/paths.json``, and a component-with-record control. Default
    requests and explicit ``with`` roots check both missing-record cases in
    either order: ``otherdep`` precedes the record-less main only as an explicit
    root; ``zzother`` precedes the record-less component by default, while making
    that component an explicit root puts it first.
    """
    server_root = root / "channel"
    channel = server_root / "conda-forge" / "linux-64"
    channel.mkdir(parents=True)
    records: dict = {}

    def package(name, depends, files, include_paths=True):
        fixture_package(channel, records, name, depends, files, include_paths)

    # The requested metapackage: only a non-executable file in bin.
    package(
        "reviewmeta",
        [f"reviewmeta-core ={FIXTURE_VERSION}", f"otherdep ={FIXTURE_VERSION}"],
        [("bin/README", b"documentation\n", 0o644)],
    )
    # Its direct same-prefix component, and a transitive one under it.
    package(
        "reviewmeta-core",
        [f"reviewmeta-extra ={FIXTURE_VERSION}"],
        [("bin/metacmd", b"#!/bin/sh\necho reviewmeta-metacmd\n", 0o755)],
    )
    package(
        "reviewmeta-extra",
        [],
        [("bin/extra", b"#!/bin/sh\necho extra-1.0.0\n", 0o755)],
    )
    # A non-prefix dependency with its own tool and a same-named program.
    package(
        "otherdep",
        [],
        [
            ("bin/othertool", b"#!/bin/sh\necho othertool-1.0.0\n", 0o755),
            ("bin/reviewmeta", b"#!/bin/sh\necho shadow-reviewmeta\n", 0o755),
        ],
    )
    # The control: a main package that really does ship a command.
    package(
        "reviewcontrol",
        [f"reviewcontrol-core ={FIXTURE_VERSION}"],
        [("bin/owncmd", b"#!/bin/sh\necho owncmd-1.0.0\n", 0o755)],
    )
    package(
        "reviewcontrol-core",
        [],
        [("bin/metacmd", b"#!/bin/sh\necho reviewcontrol-metacmd\n", 0o755)],
    )
    # Known(empty): the requested package is matched but ships no paths record.
    package(
        "reviewempty",
        [f"otherdep ={FIXTURE_VERSION}"],
        [("share/doc/reviewempty/README", b"documentation\n", 0o644)],
        include_paths=False,
    )
    # The same family shape under another name; installed with its component as
    # an explicit root so the component extracts first.
    package(
        "reviewrev",
        [f"reviewrev-core ={FIXTURE_VERSION}", f"otherdep ={FIXTURE_VERSION}"],
        [("bin/README", b"documentation\n", 0o644)],
    )
    package(
        "reviewrev-core",
        [],
        [("bin/revcmd", b"#!/bin/sh\necho reviewrev-revcmd\n", 0o755)],
    )
    # A direct component that ships a command but omits `info/paths.json`, and
    # the control with the same shape whose component does ship the record.
    # For the default request, the solver extracts `zzother` between the main
    # package and the component, so its record is left in the shared prefix when
    # the component lands. Making the component an explicit root reverses that
    # order; a prefix-reading capture would fail in either direction.
    package(
        "reviewchild",
        [f"reviewchild-core ={FIXTURE_VERSION}", f"zzother ={FIXTURE_VERSION}"],
        [("bin/README", b"documentation\n", 0o644)],
    )
    package(
        "reviewchild-core",
        [],
        [("bin/childcmd", b"#!/bin/sh\necho reviewchild-childcmd\n", 0o755)],
        include_paths=False,
    )
    package(
        "reviewchild2",
        [f"reviewchild2-core ={FIXTURE_VERSION}", f"zzother ={FIXTURE_VERSION}"],
        [("bin/README", b"documentation\n", 0o644)],
    )
    package(
        "reviewchild2-core",
        [],
        [("bin/child2cmd", b"#!/bin/sh\necho reviewchild2-child2cmd\n", 0o755)],
    )
    package(
        "zzother",
        [],
        [
            ("bin/zzcmd", b"#!/bin/sh\necho zzcmd-1.0.0\n", 0o755),
            ("bin/reviewchild", b"#!/bin/sh\necho shadow-reviewchild\n", 0o755),
            ("bin/reviewchild2", b"#!/bin/sh\necho shadow-reviewchild2\n", 0o755),
        ],
    )

    (channel / "repodata.json").write_text(
        json.dumps(
            {
                "info": {"subdir": "linux-64"},
                "packages": records,
                "packages.conda": {},
                "repodata_version": 1,
            }
        )
    )
    noarch = server_root / "conda-forge" / "noarch"
    noarch.mkdir()
    (noarch / "repodata.json").write_text(
        json.dumps(
            {
                "info": {"subdir": "noarch"},
                "packages": {},
                "packages.conda": {},
                "repodata_version": 1,
            }
        )
    )
    return server_root


def serve_fixture_channel(server_root: Path, log_path: Path):
    """Serve ``server_root`` on a loopback port and log every request."""

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(server_root), **kwargs)

        def log_message(self, format, *args):
            with log_path.open("a") as handle:
                handle.write((format % args) + "\n")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def archive_order(log_path: Path) -> list[str]:
    """The archives the CLI downloaded, in the order it unpacked them."""
    names: list[str] = []
    if not log_path.exists():
        return names
    for line in log_path.read_text().splitlines():
        match = re.search(r"GET /[^ ]*/([^ /]+\.tar\.bz2)", line)
        if match:
            names.append(match.group(1))
    return names


def install_fixture_tool(
    recorder: Recorder,
    root: Path,
    osdk: Path,
    shim: Path,
    server_root: Path,
    tool: str,
    state_name: str | None = None,
):
    """Prepare one isolated state root and serve the channel for it.

    Each scenario gets its own ``HOME``/``OSDK_*`` tree, so ``use -g`` pins only
    that tool and the generated shims point into that scenario's prefix. The
    loopback server is per-scenario too, so its request log records exactly the
    archives this scenario downloaded.

    ``state_name`` lets one tool be installed twice (once forward, once with a
    ``with`` that reorders extraction) without sharing a state root.
    """
    state = root / (state_name or tool)
    env = environment(state)
    install_binaries(state, osdk, shim)
    log_path = state / "channel-requests.log"
    log_path.write_text("")
    server = serve_fixture_channel(server_root, log_path)
    base = f"http://127.0.0.1:{server.server_port}"
    config = Path(env["OSDK_CONFIG_DIR"]) / "config.toml"
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(
        f'[sources."conda:{tool}"]\n'
        f'pin = "fixture"\n'
        f'[[sources."conda:{tool}".custom]]\n'
        f'id = "fixture"\n'
        f'kind = "custom"\n'
        f'download_url = "{base}"\n'
        f'enabled = true\n'
    )
    return state, env, server, log_path


def finish_fixture_tool(recorder, tool, server, log_path):
    server.shutdown()
    recorder.artifacts.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(log_path, recorder.artifacts / f"{tool}-channel-requests.log")


def record_prefix(recorder: Recorder, root: Path, tool: str, tag: str = "") -> Path | None:
    """Copy the ownership and manifest records and print the real shim targets.

    ``tag`` distinguishes two snapshots of the same prefix (the legacy group
    records the state before and after a forced reinstall), so the earlier
    files are not overwritten by the later ones.
    """
    installs = root / "osdk/installs/conda" / tool
    prefix = find_prefix(root, tool)
    if prefix is None:
        recorder.check(f"{tool} install prefix exists", False, str(installs))
        return None
    records = recorder.artifacts / "records"
    records.mkdir(parents=True, exist_ok=True)
    snapshot = f"{tool}{'-' + tag if tag else ''}"
    for name in (".osdk-conda-paths.json", ".osdk-install.json", ".osdk-artifact.json"):
        source = prefix / name
        if source.exists():
            shutil.copyfile(source, records / f"{snapshot}-{name.lstrip('.')}")
    config = root / "osdk/config/config.toml"
    if config.exists():
        shutil.copyfile(config, records / f"{snapshot}-config.toml")
    recorder.note(f"{tool} prefix{f' ({tag})' if tag else ''}: {prefix}")

    owned = []
    paths_file = prefix / ".osdk-conda-paths.json"
    if paths_file.exists():
        try:
            owned = json.loads(paths_file.read_text())
        except json.JSONDecodeError:
            recorder.check(f"{tool} ownership record is valid JSON", False)
    recorder.check(
        f"{tool} ownership paths use forward slashes",
        all("\\" not in path for path in owned),
        f"{len(owned)} paths",
    )
    return prefix


def manifest_ownership(prefix: Path) -> dict[str, bool]:
    manifest = json.loads((prefix / ".osdk-install.json").read_text())
    # `owned` is skipped when true, so absence means the package owns it.
    return {bin["name"]: bin.get("owned", True) for bin in manifest["bins"]}


def completion_marker_evidence(recorder, prefix: Path, tag: str) -> dict:
    """Keep the completion marker's bytes and stat before and after a reinstall.

    A reinstall is supposed to rewrite the marker, but its content is a stable
    format, so two installs can produce byte-identical files. The evidence is
    therefore the file's own timestamp and inode metadata, with the content
    recorded next to it instead of being asserted to change.
    """
    marker = prefix / ".osdk-complete"
    stat = marker.stat() if marker.exists() else None
    content = None
    if marker.is_file():
        try:
            content = marker.read_text(errors="replace")
        except OSError:
            content = None
    evidence = {
        "path": str(marker),
        "exists": marker.is_file(),
        "mtime_ns": stat.st_mtime_ns if stat else None,
        "ctime_ns": stat.st_ctime_ns if stat else None,
        "ino": stat.st_ino if stat else None,
        "size": stat.st_size if stat else None,
        "sha256": sha256(marker) if marker.is_file() else None,
        "content": content,
    }
    records = recorder.artifacts / "records"
    records.mkdir(parents=True, exist_ok=True)
    if marker.is_file():
        shutil.copyfile(marker, records / f"completion-marker-{tag}")
    (records / f"completion-marker-{tag}.json").write_text(
        json.dumps(evidence, indent=2) + "\n"
    )
    recorder.note(
        "completion marker "
        f"({tag}): exists={evidence['exists']} mtime_ns={evidence['mtime_ns']} "
        f"ctime_ns={evidence['ctime_ns']} size={evidence['size']} "
        f"sha256={evidence['sha256']}"
    )
    return evidence


def shell_lookup(recorder, root, env, label, names):
    """Resolve each name through this group's shims dir, recorded per name.

    One merged shell run would report a single exit code, so a name that fails
    to resolve could hide behind the others. Each lookup keeps its own rc.
    """
    shim_dir = root / "osdk/data/shims"
    results = {}
    for name in names:
        rc, out, err, timed_out = recorder.command(
            f"{label}-{name}",
            [
                "/bin/bash",
                "--noprofile",
                "--norc",
                "-c",
                f'export PATH="{shim_dir}:$PATH"; command -v {name}',
            ],
            env,
            cwd=root / "work",
            timeout=120,
        )
        results[name] = (rc, out.strip(), timed_out)
    return results


def shim_version(recorder, root, env, shim_dir, name, label_prefix):
    """Run `<name> --version` through the shims, keeping its own result."""
    rc, out, err, timed_out = recorder.command(
        f"{label_prefix}-{name}",
        [
            "/bin/bash",
            "--noprofile",
            "--norc",
            "-c",
            f'export PATH="{shim_dir}:$PATH"; {name} --version',
        ],
        env,
        cwd=root / "work",
        timeout=120,
    )
    return name, rc, out, err, timed_out


def assert_versions(recorder, results, expected_version):
    """Assert each program independently, from its own command result.

    Checking one merged blob would let a single failing command hide behind the
    others' correct output, so every name's rc, version and MariaDB check stand
    on their own.
    """
    for name, rc, out, err, _ in results:
        combined = out + err
        recorder.check(f"{name} --version exits 0", rc == 0, f"rc={rc}")
        recorder.check(
            f"{name} reports {expected_version}",
            rc == 0 and expected_version in combined,
            combined.strip().replace("\n", " | ")[:200],
        )
        recorder.check(
            f"{name} is not the system MariaDB",
            "MariaDB" not in combined,
            combined.strip()[:200],
        )


def expose_globally_and_call_from_elsewhere(
    recorder, root, env, osdk, hint, withheld
):
    """Follow the recovery hint, then leave the directory and call the command.

    The hint has to write to the layer that selected the version. A tool
    installed with ``use -g`` and recovered by a project-level ``config set``
    looks fixed inside that project and is broken everywhere else, which is the
    failure this drives end to end. The example in the hint is a placeholder
    for a metapackage whose own commands are all published, so substitute a
    real withheld command.
    """
    recorder.check(
        "the expose hint is scoped to the global selection",
        hint is not None and "config set -g shims.conda:mysql.expose" in hint,
        hint or "<missing>",
    )
    candidate = next(
        (name for name in ("zstd", "protoc") if name in withheld),
        None,
    )
    recorder.check(
        "a real withheld command is available to expose",
        candidate is not None,
        f"withheld={withheld}",
    )
    if candidate is None:
        return
    rc, out, err, _ = recorder.command(
        "expose-global",
        [
            str(osdk),
            "config",
            "set",
            "-g",
            "shims.conda:mysql.expose",
            candidate,
        ],
        env,
        cwd=root / "work",
    )
    recorder.check("global expose exits 0", rc == 0, f"rc={rc} {err.strip()[:200]}")
    rc, out, err, _ = recorder.command(
        "reshim-after-expose",
        [str(osdk), "reshim"],
        env,
        cwd=root / "work",
        timeout=300,
    )
    recorder.check("reshim after global expose exits 0", rc == 0, f"rc={rc}")
    elsewhere = root / "elsewhere"
    elsewhere.mkdir(parents=True, exist_ok=True)
    shims = root / "osdk/data/shims"

    # A bare `candidate --version` after prepending the shims dir can pass on
    # the system binary of the same name. Record that binary first, then require
    # the group's own shim and the prefix's own executable to be what answers.
    rc_ext, out_ext, err_ext, _ = recorder.command(
        f"external-path-{candidate}",
        [
            "/bin/bash",
            "--noprofile",
            "--norc",
            "-c",
            f'export PATH="/usr/bin:/bin"; command -v {candidate}',
        ],
        env,
        cwd=elsewhere,
        timeout=120,
    )
    external = out_ext.strip() if rc_ext == 0 else ""
    recorder.note(f"EXTERNAL_PATH_{candidate.upper()}={external!r}")
    shim_path = shims / candidate
    shim_exists = shim_path.is_symlink()
    recorder.note(f"SHIM_EXISTS={shim_exists} path={shim_path}")
    recorder.check("the exposed shim exists", shim_exists, str(shim_path))
    recorder.check(
        "the system binary is not the group's shim",
        external != str(shim_path),
        f"external={external!r} shim={shim_path}",
    )

    prefix = find_prefix(root, "mysql")
    prefix_bin = prefix / "bin" / candidate if prefix is not None else None
    prefix_combined = ""
    if prefix_bin is not None and prefix_bin.is_file():
        rc_prefix, out_prefix, err_prefix, _ = recorder.command(
            f"prefix-{candidate}-version",
            [str(prefix_bin), "--version"],
            env,
            cwd=elsewhere,
            timeout=120,
        )
        prefix_combined = (out_prefix + err_prefix).strip()
        recorder.check(
            f"the prefix's own {candidate} runs",
            rc_prefix == 0,
            (out_prefix + err_prefix).strip()[:200],
        )
    else:
        recorder.check(
            f"the prefix carries its own {candidate}", False, str(prefix_bin)
        )

    rc, out, err, _ = recorder.command(
        f"exposed-{candidate}-shim-direct",
        [str(shim_path), "--version"],
        env,
        cwd=elsewhere,
        timeout=120,
    )
    shim_combined = (out + err).strip()
    recorder.check(
        "the group's exposed shim runs directly", rc == 0, shim_combined[:200]
    )
    recorder.check(
        "the shim serves the prefix's own binary, not the system tool",
        rc == 0 and prefix_combined != "" and shim_combined == prefix_combined,
        f"shim={shim_combined[:120]} prefix={prefix_combined[:120]}",
    )

    rc, out, err, _ = recorder.command(
        f"exposed-{candidate}-path",
        [
            "/bin/bash",
            "--noprofile",
            "--norc",
            "-c",
            f'export PATH="{shims}:/usr/bin:/bin"; command -v {candidate}',
        ],
        env,
        cwd=elsewhere,
        timeout=120,
    )
    recorder.check(
        "PATH resolves the exposed command to the group's shim",
        rc == 0 and out.strip() == str(shim_path),
        out.strip()[:200],
    )

    # Negative control: with the shim moved aside the same success assertion
    # must fail. If it still passes, the system binary answered and the probe
    # above was not testing the shim at all.
    hidden = shims / f"{candidate}.probe-hidden"
    moved = False
    if shim_exists:
        shim_path.rename(hidden)
        moved = True
    try:
        rc_moved, out_moved, err_moved, _ = recorder.command(
            f"exposed-{candidate}-shim-moved",
            [str(shim_path), "--version"],
            env,
            cwd=elsewhere,
            timeout=120,
        )
        rc_path, out_path, err_path, _ = recorder.command(
            f"exposed-{candidate}-path-after-move",
            [
                "/bin/bash",
                "--noprofile",
                "--norc",
                "-c",
                f'export PATH="{shims}:/usr/bin:/bin"; command -v {candidate}',
            ],
            env,
            cwd=elsewhere,
            timeout=120,
        )
        recorder.check(
            "moving the group's shim makes the direct call fail",
            rc_moved != 0,
            (out_moved + err_moved).strip()[:200],
        )
        recorder.check(
            "moving the group's shim stops PATH from resolving to it",
            out_path.strip() != str(shim_path),
            out_path.strip()[:200],
        )
    finally:
        if moved:
            hidden.rename(shim_path)

    recorder.note(f"CHECK_FAILURES={recorder.failures}")


def mysql_group(
    recorder: Recorder,
    root: Path,
    osdk: Path,
    shim: Path,
    expect: str,
) -> None:
    env = environment(root)
    install_binaries(root, osdk, shim)
    recorder.note(f"\n===== mysql group (expect {expect}) =====")
    recorder.note(f"root: {root}")
    recorder.note(f"osdk: {osdk} sha256={sha256(osdk)}")
    recorder.note(f"shim: {shim} sha256={sha256(shim)}")

    rc, out, _, _ = recorder.command(
        "version", [str(root / "bin/osdk"), "--version"], env, cwd=root / "work"
    )
    recorder.check("osdk --version exits 0", rc == 0, f"rc={rc}")

    rc, out, _, _ = recorder.command(
        "use-global",
        [str(root / "bin/osdk"), "use", "-g", "conda:mysql@8.0"],
        env,
        cwd=root / "work",
        timeout=900,
    )
    recorder.check("use -g conda:mysql@8.0 exits 0", rc == 0, f"rc={rc}")
    recorder.check(
        "the solved version is 8.0.33",
        MYSQL_VERSION in out,
        out.strip().splitlines()[-1] if out.strip() else "",
    )

    rc, out, _, _ = recorder.command(
        "reshim", [str(root / "bin/osdk"), "reshim"], env, cwd=root / "work", timeout=300
    )
    recorder.check("reshim exits 0", rc == 0, f"rc={rc}")

    shims = root / "osdk/data/shims"
    present = {name: (shims / name).is_symlink() for name in MYSQL_EXPECTED}
    recorder.note(f"shim presence: {present}")

    rc, out, _, _ = recorder.command(
        "where-bins",
        [str(root / "bin/osdk"), "where", "conda:mysql@8.0.33", "--bins"],
        env,
        cwd=root / "work",
    )
    recorder.check("where --bins exits 0", rc == 0, f"rc={rc}")
    published, withheld, hint = parse_bins(out)
    recorder.note(f"published={published}")
    recorder.note(f"withheld={withheld}")
    recorder.note(f"hint={hint!r}")

    if expect == "fixed":
        for name in MYSQL_EXPECTED:
            recorder.check(
                f"published includes {name}", name in published, f"published={published}"
            )
            recorder.check(f"shims has {name}", present[name], str(shims / name))
        for name in MYSQL_WITHHELD:
            recorder.check(
                f"published excludes closure tool {name}",
                name not in published,
                f"published={published}",
            )
        for name in ("openssl", "zstd"):
            recorder.check(
                f"withheld includes closure tool {name}",
                name in withheld,
                f"withheld={withheld}",
            )
        if hint is not None:
            recorder.check("the expose hint does not name c_rehash", "c_rehash" not in hint, hint)
    else:
        for name in MYSQL_EXPECTED:
            recorder.check(
                f"baseline publishes no {name}", name not in published, f"published={published}"
            )
            recorder.check(f"baseline has no {name} shim", not present[name], str(shims / name))

    # PATH resolution and versions through the real shims.
    lookups = shell_lookup(
        recorder, root, env, "shell-lookup", MYSQL_EXPECTED + ["openssl", "zstd"]
    )
    resolved = {name: (out if rc == 0 else "") for name, (rc, out, _) in lookups.items()}
    recorder.note(f"resolved: {resolved}")
    shim_dir = str(shims)
    if expect == "fixed":
        for name in MYSQL_EXPECTED:
            recorder.check(
                f"PATH resolves {name} to this group's shims",
                resolved.get(name, "").startswith(shim_dir),
                resolved.get(name, ""),
            )
        recorder.check(
            "openssl is not taken from the conda shims",
            not resolved.get("openssl", "").startswith(shim_dir),
            resolved.get("openssl", ""),
        )
        recorder.check(
            "zstd is not taken from the conda shims",
            not resolved.get("zstd", "").startswith(shim_dir),
            resolved.get("zstd", ""),
        )

        version_results = [
            shim_version(recorder, root, env, shims, name, "shim-version")
            for name in MYSQL_EXPECTED
        ]
        assert_versions(recorder, version_results, MYSQL_VERSION)
        # Run last: it exposes a withheld command globally and reshims, so it
        # must not pollute the default-state lookups asserted above.
        expose_globally_and_call_from_elsewhere(recorder, root, env, osdk, hint, withheld)
    else:
        for name in MYSQL_EXPECTED:
            recorder.check(
                f"baseline does not resolve {name} to the shims",
                not resolved.get(name, "").startswith(shim_dir),
                resolved.get(name, ""),
            )

    # `exec -t` runs the requested tool regardless of the published set.
    for name in MYSQL_EXPECTED:
        rc, out, _, _ = recorder.command(
            f"exec-t-{name}",
            [
                str(root / "bin/osdk"),
                "exec",
                "-t",
                "conda:mysql@8.0",
                "--",
                name,
                "--version",
            ],
            env,
            cwd=root / "work",
            timeout=300,
        )
        recorder.check(f"exec -t {name} exits 0", rc == 0, f"rc={rc}")
        recorder.check(f"exec -t {name} reports {MYSQL_VERSION}", MYSQL_VERSION in out, out.strip()[:300])

    # The wrong form keeps the real failure and gains the correction.
    rc, out, err, _ = recorder.command(
        "exec-without-tool-flag",
        [str(root / "bin/osdk"), "exec", "conda:mysql@8.0", "--", "mysqld"],
        env,
        cwd=root / "work",
    )
    combined = out + err
    recorder.check("exec without --tool fails", rc != 0, f"rc={rc}")
    recorder.check(
        "the failure names the program it tried to run",
        "conda:mysql@8.0" in combined,
        combined.strip()[:300],
    )
    recorder.check(
        "the original failure reason is kept",
        "No such file" in combined or "not found" in combined.lower(),
        combined.strip()[:300],
    )
    if expect == "fixed":
        recorder.check(
            "the correction uses -t and a single separator",
            "osdk exec -t conda:mysql@8.0 -- mysqld" in combined and "-- --" not in combined,
            combined.strip()[:400],
        )
    else:
        recorder.check(
            "the baseline has no correction",
            "osdk exec -t" not in combined,
            combined.strip()[:300],
        )

    prefix = record_prefix(recorder, root, "mysql")
    if prefix is not None:
        owned = manifest_ownership(prefix)
        recorder.note(f"manifest owned: { {name: owned.get(name) for name in MYSQL_EXPECTED + MYSQL_WITHHELD} }")
        if expect == "fixed":
            paths_file = prefix / ".osdk-conda-paths.json"
            owned_paths = json.loads(paths_file.read_text()) if paths_file.exists() else []
            for name in MYSQL_EXPECTED:
                recorder.check(
                    f"ownership record captured the component binary {name}",
                    any(
                        path == f"bin/{name}" or path.endswith(f"/bin/{name}")
                        for path in owned_paths
                    ),
                    f"{len(owned_paths)} owned paths",
                )
            for name in MYSQL_EXPECTED:
                recorder.check(
                    f"manifest marks {name} owned by the request",
                    owned.get(name) is True,
                    f"owned={owned.get(name)}",
                )
            for name in MYSQL_WITHHELD:
                recorder.check(
                    f"manifest keeps {name} unowned",
                    owned.get(name) is False,
                    f"owned={owned.get(name)}",
                )
        else:
            # The baseline must have installed the real package; the defect is
            # the empty published set for a *known* ownership record, not a
            # failed solve or the unknown-ownership fallback. mysql owns 41
            # non-bin files, so a non-empty record proves Known(empty commands).
            paths_file = prefix / ".osdk-conda-paths.json"
            owned_paths = json.loads(paths_file.read_text()) if paths_file.exists() else []
            recorder.check(
                "baseline ownership is known (non-empty record), not the unknown fallback",
                len(owned_paths) > 0,
                f"{len(owned_paths)} owned paths",
            )
            for name in MYSQL_EXPECTED:
                recorder.check(
                    f"baseline manifest keeps {name} unowned",
                    owned.get(name) is False,
                    f"owned={owned.get(name)}",
                )


def postgresql_group(recorder: Recorder, root: Path, osdk: Path, shim: Path, expect: str) -> None:
    env = environment(root)
    install_binaries(root, osdk, shim)
    recorder.note(f"\n===== postgresql group (expect {expect}) =====")
    recorder.note(f"root: {root}")

    rc, out, _, _ = recorder.command(
        "use-global",
        [str(root / "bin/osdk"), "use", "-g", f"conda:postgresql@{POSTGRES_VERSION}"],
        env,
        cwd=root / "work",
        timeout=900,
    )
    recorder.check("use -g conda:postgresql@16.16 exits 0", rc == 0, f"rc={rc}")

    rc, out, _, _ = recorder.command(
        "reshim", [str(root / "bin/osdk"), "reshim"], env, cwd=root / "work", timeout=300
    )
    recorder.check("reshim exits 0", rc == 0, f"rc={rc}")

    rc, out, _, _ = recorder.command(
        "where-bins",
        [str(root / "bin/osdk"), "where", f"conda:postgresql@{POSTGRES_VERSION}", "--bins"],
        env,
        cwd=root / "work",
    )
    recorder.check("where --bins exits 0", rc == 0, f"rc={rc}")
    published, withheld, hint = parse_bins(out)
    recorder.note(f"published={published}")
    recorder.note(f"withheld={withheld}")
    recorder.note(f"hint={hint!r}")
    recorder.check(
        "the published set is unchanged (33 commands)",
        set(published) == POSTGRES_PUBLISHED,
        f"missing={sorted(POSTGRES_PUBLISHED - set(published))} extra={sorted(set(published) - POSTGRES_PUBLISHED)}",
    )
    recorder.check("openssl stays withheld", "openssl" not in published and "openssl" in withheld)

    shims = root / "osdk/data/shims"
    tools = ["postgres", "psql", "initdb", "pg_ctl"]
    for name in tools:
        recorder.check(f"shims has {name}", (shims / name).is_symlink(), str(shims / name))

    version_results = [
        shim_version(recorder, root, env, shims, name, "shim-version") for name in tools
    ]
    assert_versions(recorder, version_results, POSTGRES_VERSION)

    prefix = record_prefix(recorder, root, "postgresql")
    if prefix is not None:
        owned = manifest_ownership(prefix)
        for name in tools:
            recorder.check(
                f"manifest marks {name} owned",
                owned.get(name) is True,
                f"owned={owned.get(name)}",
            )


def legacy_group(
    recorder: Recorder,
    root: Path,
    osdk: Path,
    shim: Path,
    legacy_osdk: Path,
    legacy_shim: Path,
) -> None:
    """Old install -> swap binary -> old-manifest behaviour -> forced reinstall.

    The baseline installs ``conda:mysql`` before the component rule, so its
    ownership record names only the main package's files and its manifest
    withholds every command. The reviewed binary must keep that state until a
    minimal forced reinstall rewrites the record, must preserve the user's
    per-tool expose/exclude throughout, and must update the same prefix.
    """
    env = environment(root)
    recorder.note("\n===== legacy group =====")
    recorder.note(f"root: {root}")
    recorder.note(f"baseline osdk: {legacy_osdk} sha256={sha256(legacy_osdk)}")
    recorder.note(f"baseline shim: {legacy_shim} sha256={sha256(legacy_shim)}")
    recorder.note(f"reviewed osdk: {osdk} sha256={sha256(osdk)}")
    recorder.note(f"reviewed shim: {shim} sha256={sha256(shim)}")

    bin_dir = root / "bin"
    work = root / "work"
    elsewhere = root / "elsewhere"
    elsewhere.mkdir(parents=True, exist_ok=True)

    # --- Phase 1: the released pre-fix binary installs the prefix -----------
    install_binary(root, legacy_osdk, "osdk")
    install_binary(root, legacy_shim, "osdk-shim")
    rc, out, _, _ = recorder.command(
        "legacy-version",
        [str(bin_dir / "osdk"), "--version"],
        env,
        cwd=work,
    )
    recorder.check("the baseline reports its own version", rc == 0 and "0.0.15" in out, out.strip())

    rc, out, _, _ = recorder.command(
        "legacy-use-global",
        [str(bin_dir / "osdk"), "use", "-g", "conda:mysql@8.0"],
        env,
        cwd=work,
        timeout=900,
    )
    recorder.check("the baseline use -g exits 0", rc == 0, f"rc={rc}")
    recorder.check(
        "the baseline solved 8.0.33",
        MYSQL_VERSION in out,
        out.strip().splitlines()[-1] if out.strip() else "",
    )

    old_prefix = record_prefix(recorder, root, "mysql", tag="legacy")
    if old_prefix is None:
        return
    old_paths = json.loads((old_prefix / ".osdk-conda-paths.json").read_text())
    old_manifest = json.loads((old_prefix / ".osdk-install.json").read_text())
    old_owned = manifest_ownership(old_prefix)
    old_options = old_manifest.get("identity", {}).get("material_options", {})
    recorder.note(f"legacy material_options: {old_options}")
    legacy_marker = completion_marker_evidence(recorder, old_prefix, "legacy")
    recorder.check(
        "the legacy record is main-only: it names no component binary",
        not any(path == "bin/mysqld" or path.endswith("/bin/mysqld") for path in old_paths),
        f"{len(old_paths)} paths",
    )
    for name in MYSQL_EXPECTED:
        recorder.check(
            f"the legacy manifest withholds {name}",
            old_owned.get(name) is False,
            f"owned={old_owned.get(name)}",
        )

    # The user's manual settings on the old install. `zstd` is withheld by
    # default and `mysqladmin` is a component command, so the two settings
    # cover expose surviving and exclude winning.
    for key, value in (
        ("shims.conda:mysql.expose", "zstd"),
        ("shims.conda:mysql.exclude", "mysqladmin"),
    ):
        rc, _, err, _ = recorder.command(
            f"legacy-config-set-{key.rsplit('.', 1)[-1]}",
            [str(bin_dir / "osdk"), "config", "set", "-g", key, value],
            env,
            cwd=work,
        )
        recorder.check(f"the baseline sets {key}", rc == 0, f"rc={rc} {err.strip()[:200]}")

    # --- Phase 2: swap in the reviewed binaries, before any reinstall --------
    install_binary(root, osdk, "osdk")
    install_binary(root, shim, "osdk-shim")
    rc, out, _, _ = recorder.command(
        "reviewed-version", [str(bin_dir / "osdk"), "--version"], env, cwd=work
    )
    recorder.check("the reviewed osdk runs", rc == 0, out.strip())

    # A plain `use` is not a reinstall: it must keep the old record, so the
    # user is not silently migrated just by activating the tool.
    rc, out, err, _ = recorder.command(
        "use-old-manifest",
        [str(bin_dir / "osdk"), "use", "-g", "conda:mysql@8.0"],
        env,
        cwd=work,
        timeout=300,
    )
    recorder.check(
        "a plain use over the old install exits 0 without reinstalling",
        rc == 0 and "installing" not in (out + err),
        (out + err).strip()[:200],
    )

    rc, _, _, _ = recorder.command(
        "reshim-old-manifest",
        [str(bin_dir / "osdk"), "reshim"],
        env,
        cwd=work,
        timeout=300,
    )
    recorder.check("reshim over the old manifest exits 0", rc == 0, f"rc={rc}")
    shims = root / "osdk/data/shims"
    recorder.check(
        "the old manifest still withholds mysqld after the swap",
        not (shims / "mysqld").is_symlink(),
        str(shims / "mysqld"),
    )
    recorder.check(
        "the exposed zstd is already reachable from the old manifest",
        (shims / "zstd").is_symlink(),
        str(shims / "zstd"),
    )
    recorder.check(
        "the excluded mysqladmin is already trimmed from the old manifest",
        not (shims / "mysqladmin").is_symlink(),
        str(shims / "mysqladmin"),
    )

    # --- Phase 3: minimal forced reinstall ----------------------------------
    rc, out, err, _ = recorder.command(
        "forced-reinstall",
        [str(bin_dir / "osdk"), "install", "--force", "conda:mysql@8.0.33"],
        env,
        cwd=work,
        timeout=900,
    )
    recorder.check("osdk install --force exits 0", rc == 0, f"rc={rc}")
    recorder.check(
        "the reinstall reports 8.0.33",
        MYSQL_VERSION in (out + err),
        (out + err).strip()[-300:],
    )

    prefixes = sorted(
        path
        for path in (root / "osdk/installs/conda/mysql").glob("*/*")
        if path.is_dir()
    )
    recorder.check(
        "the reinstall reused the original prefix",
        prefixes == [old_prefix],
        f"before={old_prefix} after={prefixes}",
    )

    new_prefix = record_prefix(recorder, root, "mysql", tag="reinstalled")
    if new_prefix is None:
        return
    new_paths = json.loads((new_prefix / ".osdk-conda-paths.json").read_text())
    new_manifest = json.loads((new_prefix / ".osdk-install.json").read_text())
    new_owned = manifest_ownership(new_prefix)
    new_options = new_manifest.get("identity", {}).get("material_options", {})
    recorder.check(
        "the reinstall kept the original material options",
        new_options == old_options,
        f"before={old_options} after={new_options}",
    )
    for name in MYSQL_EXPECTED:
        recorder.check(
            f"the new record captured {name}",
            any(
                path == f"bin/{name}" or path.endswith(f"/bin/{name}")
                for path in new_paths
            ),
            f"{len(new_paths)} paths",
        )
        recorder.check(
            f"the new manifest owns {name}",
            new_owned.get(name) is True,
            f"owned={new_owned.get(name)}",
        )
    reinstalled_marker = completion_marker_evidence(recorder, new_prefix, "reinstalled")
    recorder.check(
        "the completion marker existed before the reinstall",
        legacy_marker["exists"],
        str(legacy_marker["path"]),
    )
    recorder.check(
        "the completion marker still exists after the reinstall",
        reinstalled_marker["exists"],
        str(reinstalled_marker["path"]),
    )
    # The marker format is stable, so two installs may write identical bytes.
    # A changed timestamp (or inode) is the evidence that it was rewritten.
    marker_rewritten = (
        reinstalled_marker["exists"]
        and (
            reinstalled_marker["mtime_ns"] != legacy_marker["mtime_ns"]
            or reinstalled_marker["ctime_ns"] != legacy_marker["ctime_ns"]
            or reinstalled_marker["ino"] != legacy_marker["ino"]
        )
    )
    recorder.check(
        "the reinstall rewrote the completion marker",
        marker_rewritten,
        "before "
        f"mtime_ns={legacy_marker['mtime_ns']} ctime_ns={legacy_marker['ctime_ns']} "
        f"ino={legacy_marker['ino']}; after "
        f"mtime_ns={reinstalled_marker['mtime_ns']} ctime_ns={reinstalled_marker['ctime_ns']} "
        f"ino={reinstalled_marker['ino']}",
    )

    # The settings survive the reinstall and are still scoped globally.
    for key, expected in (
        ("shims.conda:mysql.expose", "zstd"),
        ("shims.conda:mysql.exclude", "mysqladmin"),
    ):
        rc, out, _, _ = recorder.command(
            f"config-get-{key.rsplit('.', 1)[-1]}",
            [str(bin_dir / "osdk"), "config", "get", "-g", key],
            env,
            cwd=elsewhere,
        )
        recorder.check(f"{key} is preserved", rc == 0 and expected in out, out.strip()[:200])

    rc, _, _, _ = recorder.command(
        "reshim-after-reinstall",
        [str(bin_dir / "osdk"), "reshim"],
        env,
        cwd=elsewhere,
        timeout=300,
    )
    recorder.check("reshim after the reinstall exits 0", rc == 0, f"rc={rc}")

    # From outside any project, through the real shims.
    version_results = [
        shim_version(recorder, root, env, shims, name, "legacy-shim-version")
        for name in ("mysqld", "mysql")
    ]
    assert_versions(recorder, version_results, MYSQL_VERSION)
    recorder.check(
        "exclude still wins over the now-owned mysqladmin",
        not (shims / "mysqladmin").is_symlink(),
        str(shims / "mysqladmin"),
    )
    # The exposed command must be served by this group's shim pointing at this
    # prefix, not by the system binary that happens to be on PATH. Compare the
    # shim's output with the prefix binary's own output, then move the shim
    # aside and show both the direct call and PATH resolution stop using it.
    prefix_zstd = new_prefix / "bin/zstd"
    rc_prefix, out_prefix, err_prefix, _ = recorder.command(
        "prefix-zstd-version",
        [str(prefix_zstd), "--version"],
        env,
        cwd=elsewhere,
        timeout=120,
    )
    recorder.check(
        "the prefix's own zstd runs",
        rc_prefix == 0,
        (out_prefix + err_prefix).strip()[:200],
    )
    shim_path = shims / "zstd"
    recorder.check(
        "the exposed zstd shim exists",
        shim_path.is_symlink(),
        str(shim_path),
    )
    rc, out, err, _ = recorder.command(
        "exposed-zstd-shim-direct",
        [str(shim_path), "--version"],
        env,
        cwd=elsewhere,
        timeout=120,
    )
    combined = out + err
    recorder.check("the group's zstd shim runs directly", rc == 0, combined.strip()[:200])
    recorder.check(
        "the shim serves the prefix's zstd, not the system binary",
        rc == 0 and rc_prefix == 0 and out.strip() == out_prefix.strip(),
        f"shim={out.strip()[:120]} prefix={out_prefix.strip()[:120]}",
    )
    rc, out, err, _ = recorder.command(
        "exposed-zstd-path",
        [
            "/bin/bash",
            "--noprofile",
            "--norc",
            "-c",
            f'export PATH="{shims}:/usr/bin:/bin"; command -v zstd',
        ],
        env,
        cwd=elsewhere,
        timeout=120,
    )
    recorder.check(
        "PATH resolves zstd to the group's shim",
        rc == 0 and out.strip() == str(shim_path),
        out.strip()[:200],
    )
    hidden = shims / "zstd.probe-hidden"
    shim_path.rename(hidden)
    try:
        rc_moved, out_moved, err_moved, _ = recorder.command(
            "exposed-zstd-shim-moved",
            [str(shim_path), "--version"],
            env,
            cwd=elsewhere,
            timeout=120,
        )
        rc_path, out_path, err_path, _ = recorder.command(
            "exposed-zstd-path-after-move",
            [
                "/bin/bash",
                "--noprofile",
                "--norc",
                "-c",
                f'export PATH="{shims}:/usr/bin:/bin"; command -v zstd',
            ],
            env,
            cwd=elsewhere,
            timeout=120,
        )
        recorder.check(
            "moving the group's shim makes the direct call fail",
            rc_moved != 0,
            (out_moved + err_moved).strip()[:200],
        )
        recorder.check(
            "moving the group's shim stops PATH from resolving to it",
            out_path.strip() != str(shim_path),
            out_path.strip()[:200],
        )
    finally:
        hidden.rename(shim_path)

    rc, out, err, _ = recorder.command(
        "doctor-verify",
        [str(bin_dir / "osdk"), "doctor", "--verify", "--tool", "conda:mysql"],
        env,
        cwd=elsewhere,
        timeout=600,
    )
    recorder.check(
        "doctor --verify finds no drift after the reinstall",
        rc == 0,
        (out + err).strip()[:300],
    )


def legacy_scope_group(
    recorder: Recorder,
    root: Path,
    osdk: Path,
    shim: Path,
) -> None:
    """A project override must not silently retarget a global reinstall.

    The user installed ``conda:mysql`` globally with explicit ``channels`` and
    ``with`` options. A project declares the same tool with a different ``with``.
    The documented shorthand inherits the project entry, so it materializes a
    second identity instead of repairing the original prefix. Carrying the
    original options explicitly must land back in the original prefix, keep
    those options, and leave the project's own prefix untouched.
    """
    env = environment(root)
    install_binaries(root, osdk, shim)
    recorder.note("\n===== legacy scope group =====")
    recorder.note(f"root: {root}")
    recorder.note(f"reviewed osdk: {osdk} sha256={sha256(osdk)}")
    recorder.note(f"reviewed shim: {shim} sha256={sha256(shim)}")

    work = root / "work"
    elsewhere = root / "elsewhere"
    elsewhere.mkdir(parents=True, exist_ok=True)
    bin_dir = root / "bin"

    original_spec = "conda:mysql[channels='conda-forge',with='jq']@8.0"
    rc, out, _, _ = recorder.command(
        "scope-version", [str(bin_dir / "osdk"), "--version"], env, cwd=work
    )
    recorder.check("the reviewed osdk runs", rc == 0, out.strip())

    rc, out, err, _ = recorder.command(
        "scope-use-global",
        [str(bin_dir / "osdk"), "use", "-g", original_spec],
        env,
        cwd=work,
        timeout=900,
    )
    recorder.check("the global install with channels and with exits 0", rc == 0, f"rc={rc}")
    recorder.check(
        "the global install solved 8.0.33",
        MYSQL_VERSION in (out + err),
        (out + err).strip()[-300:],
    )

    original_prefix = record_prefix(recorder, root, "mysql", tag="scope-original")
    if original_prefix is None:
        return
    original_manifest = json.loads((original_prefix / ".osdk-install.json").read_text())
    original_options = original_manifest.get("identity", {}).get("material_options", {})
    original_paths = json.loads((original_prefix / ".osdk-conda-paths.json").read_text())
    recorder.note(f"original material_options: {original_options}")
    recorder.check(
        "the original install recorded non-empty channels",
        "conda-forge" in original_options.get("channels", ""),
        f"channels={original_options.get('channels')!r}",
    )
    recorder.check(
        "the original install recorded a non-empty with list",
        "jq" in original_options.get("with", ""),
        f"with={original_options.get('with')!r}",
    )
    recorder.check(
        "the original install already owns the component commands",
        any(path == "bin/mysqld" for path in original_paths),
        f"{len(original_paths)} paths",
    )
    original_paths_hash = sha256(original_prefix / ".osdk-conda-paths.json")
    original_manifest_hash = sha256(original_prefix / ".osdk-install.json")
    original_marker = completion_marker_evidence(recorder, original_prefix, "scope-original")

    # A project that declares the same tool with a different `with`. The
    # project entry overrides the global one for an install run inside it.
    project = root / "project"
    project.mkdir(parents=True, exist_ok=True)
    project_config = project / "osdk.toml"
    project_config.write_text(
        '[tools."conda:mysql"]\nversion = "8.0"\nwith = "zstd"\n'
    )
    records = recorder.artifacts / "records"
    records.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(project_config, records / "scope-project-osdk.toml")

    def prefixes() -> list[Path]:
        return sorted(
            path
            for path in (root / "osdk/installs/conda/mysql").glob("*/*")
            if path.is_dir()
        )

    rc, out, err, _ = recorder.command(
        "scope-shorthand-reinstall",
        [str(bin_dir / "osdk"), "install", "--force", "conda:mysql@8.0.33"],
        env,
        cwd=project,
        timeout=900,
    )
    recorder.check(
        "the shorthand install inside the project exits 0",
        rc == 0,
        (out + err).strip()[-300:],
    )
    after_shorthand = prefixes()
    recorder.check(
        "the shorthand install materialized the project identity as a second prefix",
        len(after_shorthand) == 2 and original_prefix in after_shorthand,
        f"prefixes={[str(path) for path in after_shorthand]}",
    )
    project_prefix = next(
        (path for path in after_shorthand if path != original_prefix), None
    )
    if project_prefix is None:
        recorder.check("the project prefix is distinct from the original", False)
        return
    project_manifest = json.loads((project_prefix / ".osdk-install.json").read_text())
    project_options = project_manifest.get("identity", {}).get("material_options", {})
    recorder.note(f"project material_options: {project_options}")
    recorder.check(
        "the project prefix carries the project override",
        "zstd" in project_options.get("with", ""),
        f"with={project_options.get('with')!r}",
    )
    project_manifest_hash = sha256(project_prefix / ".osdk-install.json")
    recorder.check(
        "the shorthand install left the original ownership record untouched",
        sha256(original_prefix / ".osdk-conda-paths.json") == original_paths_hash,
        str(original_prefix / ".osdk-conda-paths.json"),
    )
    recorder.check(
        "the shorthand install left the original manifest untouched",
        sha256(original_prefix / ".osdk-install.json") == original_manifest_hash,
        str(original_prefix / ".osdk-install.json"),
    )

    # Carrying the original options explicitly must override the project entry.
    explicit_spec = "conda:mysql[channels='conda-forge',with='jq']@8.0.33"
    rc, out, err, _ = recorder.command(
        "scope-explicit-reinstall",
        [str(bin_dir / "osdk"), "install", "--force", explicit_spec],
        env,
        cwd=project,
        timeout=900,
    )
    recorder.check(
        "the explicit reinstall with the original options exits 0",
        rc == 0,
        (out + err).strip()[-300:],
    )
    after_explicit = prefixes()
    recorder.check(
        "the explicit reinstall reused the original prefix instead of adding a third",
        len(after_explicit) == 2 and original_prefix in after_explicit,
        f"prefixes={[str(path) for path in after_explicit]}",
    )
    reinstalled_manifest = json.loads(
        (original_prefix / ".osdk-install.json").read_text()
    )
    reinstalled_options = reinstalled_manifest.get("identity", {}).get(
        "material_options", {}
    )
    recorder.check(
        "the explicit reinstall kept the original channels and with",
        reinstalled_options == original_options,
        f"before={original_options} after={reinstalled_options}",
    )
    reinstalled_paths = json.loads(
        (original_prefix / ".osdk-conda-paths.json").read_text()
    )
    recorder.check(
        "the explicit reinstall kept the component ownership",
        any(path == "bin/mysqld" for path in reinstalled_paths),
        f"{len(reinstalled_paths)} paths",
    )
    reinstalled_marker = completion_marker_evidence(
        recorder, original_prefix, "scope-reinstalled"
    )
    recorder.check(
        "the explicit reinstall rewrote the original completion marker",
        reinstalled_marker["exists"]
        and (
            reinstalled_marker["mtime_ns"] != original_marker["mtime_ns"]
            or reinstalled_marker["ctime_ns"] != original_marker["ctime_ns"]
            or reinstalled_marker["ino"] != original_marker["ino"]
        ),
        f"before mtime_ns={original_marker['mtime_ns']} "
        f"after mtime_ns={reinstalled_marker['mtime_ns']}",
    )
    recorder.check(
        "the explicit reinstall left the project prefix untouched",
        sha256(project_prefix / ".osdk-install.json") == project_manifest_hash,
        str(project_prefix / ".osdk-install.json"),
    )

    # Outside the project the original global selection must still serve the
    # component command through this group's shims.
    rc, _, _, _ = recorder.command(
        "scope-reshim",
        [str(bin_dir / "osdk"), "reshim"],
        env,
        cwd=elsewhere,
        timeout=300,
    )
    recorder.check("reshim from outside the project exits 0", rc == 0, f"rc={rc}")
    shims = root / "osdk/data/shims"
    recorder.check(
        "the global mysqld shim is generated",
        (shims / "mysqld").is_symlink(),
        str(shims / "mysqld"),
    )
    version_results = [
        shim_version(recorder, root, env, shims, "mysqld", "scope-shim-version")
    ]
    assert_versions(recorder, version_results, MYSQL_VERSION)


def fixture_group(recorder: Recorder, root: Path, osdk: Path, shim: Path) -> None:
    """Drive the local channel through the real CLI and the real ``osdk-shim``.

    The unit tests in ``crates/osdk-core`` build the same archives in-process,
    but their shim layer uses a fake launcher and runs the prefix binary
    directly. This group is the consumption chain the user actually hits: the
    reviewed ``osdk`` solves, extracts and finalizes, ``reshim`` writes a
    symlink to the reviewed ``osdk-shim``, and the test executes that shim and
    reads its output. A bug in manifest generation, routing or reclamation
    cannot pass by only matching an in-process helper.

    No external network: a loopback server serves a fourteen-package channel,
    and each scenario gets its own state root so ``use -g`` pins only that tool
    and the shims point into that scenario's prefix.
    """
    recorder.note("\n===== fixture group (local channel, real osdk-shim) =====")
    recorder.note(f"root: {root}")
    recorder.note(f"osdk: {osdk} sha256={sha256(osdk)}")
    recorder.note(f"shim: {shim} sha256={sha256(shim)}")
    server_root = build_fixture_channel(root)

    def use_and_reshim(state, env, label, spec):
        rc, out, err, _ = recorder.command(
            f"{label}-use",
            [str(state / "bin/osdk"), "use", "-g", spec],
            env,
            cwd=state / "work",
            timeout=300,
        )
        recorder.check(f"{label}: use -g exits 0", rc == 0, (out + err).strip()[:300])
        rc, _, _, _ = recorder.command(
            f"{label}-reshim",
            [str(state / "bin/osdk"), "reshim"],
            env,
            cwd=state / "work",
            timeout=300,
        )
        recorder.check(f"{label}: reshim exits 0", rc == 0, f"rc={rc}")

    def where_bins(state, env, label, tool):
        rc, out, _, _ = recorder.command(
            f"{label}-where",
            [str(state / "bin/osdk"), "where", tool, "--bins"],
            env,
            cwd=state / "work",
        )
        recorder.check(f"{label}: where --bins exits 0", rc == 0, f"rc={rc}")
        return parse_bins(out)

    def assert_shim_serves_prefix(state, env, prefix, name, expected, label):
        shim_path = state / "osdk/data/shims" / name
        recorder.check(f"{label}: the {name} shim is a symlink", shim_path.is_symlink(), str(shim_path))
        if not shim_path.is_symlink():
            return
        recorder.check(
            f"{label}: the {name} shim points at the reviewed osdk-shim",
            os.path.realpath(shim_path) == os.path.realpath(state / "bin/osdk-shim"),
            os.path.realpath(shim_path),
        )
        rc, out, err, _ = recorder.command(
            f"{label}-shim-{name}",
            [str(shim_path)],
            env,
            cwd=state / "work",
            timeout=120,
        )
        recorder.check(
            f"{label}: the generated {name} shim exits 0",
            rc == 0,
            (out + err).strip()[:200],
        )
        recorder.check(
            f"{label}: the shim prints the component's own output",
            expected in out,
            out.strip()[:200],
        )
        binary = prefix / "bin" / name
        rc_prefix, out_prefix, err_prefix, _ = recorder.command(
            f"{label}-prefix-{name}",
            [str(binary)],
            env,
            cwd=state / "work",
            timeout=120,
        )
        recorder.check(
            f"{label}: the shim runs the owning prefix's own binary",
            rc_prefix == 0 and out.strip() == out_prefix.strip(),
            f"shim={out.strip()[:120]} prefix={out_prefix.strip()[:120]}",
        )

    # --- forward: the main package extracts first ---------------------------
    state, env, server, log = install_fixture_tool(
        recorder, root, osdk, shim, server_root, "reviewmeta"
    )
    try:
        use_and_reshim(state, env, "reviewmeta", "conda:reviewmeta@1.0.0")
        order = archive_order(log)
        recorder.note(f"reviewmeta archive order: {order}")
        recorder.check(
            "forward: the main package extracts before its direct component",
            "reviewmeta-1.0.0-0.tar.bz2" in order
            and "reviewmeta-core-1.0.0-0.tar.bz2" in order
            and order.index("reviewmeta-1.0.0-0.tar.bz2")
            < order.index("reviewmeta-core-1.0.0-0.tar.bz2"),
            f"order={order}",
        )
        published, withheld, _ = where_bins(
            state, env, "reviewmeta", "conda:reviewmeta@1.0.0"
        )
        recorder.check(
            "reviewmeta publishes metacmd", published == ["metacmd"], f"published={published}"
        )
        for name in ("extra", "othertool", "reviewmeta"):
            recorder.check(
                f"reviewmeta withholds {name}", name in withheld, f"withheld={withheld}"
            )
        prefix = record_prefix(recorder, state, "reviewmeta")
        if prefix is not None:
            owned = manifest_ownership(prefix)
            recorder.check(
                "reviewmeta manifest owns metacmd",
                owned.get("metacmd") is True,
                f"owned={owned.get('metacmd')}",
            )
            for name in ("extra", "othertool", "reviewmeta"):
                recorder.check(
                    f"reviewmeta manifest withholds {name}",
                    owned.get(name) is False,
                    f"owned={owned.get(name)}",
                )
            paths = json.loads((prefix / ".osdk-conda-paths.json").read_text())
            recorder.note(f"reviewmeta ownership record: {paths}")
            recorder.check(
                "reviewmeta ownership names the non-executable bin/README",
                "bin/README" in paths,
                f"{paths}",
            )
            recorder.check(
                "reviewmeta ownership names the component bin/metacmd",
                "bin/metacmd" in paths,
                f"{paths}",
            )
            for path in ("bin/extra", "bin/othertool", "bin/reviewmeta"):
                recorder.check(
                    f"reviewmeta ownership excludes {path}", path not in paths, f"{paths}"
                )
            manifest = json.loads((prefix / ".osdk-install.json").read_text())
            entry = next(
                (bin for bin in manifest["bins"] if bin["name"] == "metacmd"), None
            )
            recorder.check(
                "reviewmeta manifest routes metacmd to bin/metacmd",
                entry is not None and entry["path"] == "bin/metacmd",
                f"{entry}",
            )
            assert_shim_serves_prefix(
                state, env, prefix, "metacmd", "reviewmeta-metacmd", "reviewmeta"
            )
            for name in ("extra", "othertool", "reviewmeta"):
                recorder.check(
                    f"the withheld {name} has no shim",
                    not (state / "osdk/data/shims" / name).exists(),
                    str(state / "osdk/data/shims" / name),
                )

        # Per-tool expose recovers one withheld closure command through the real
        # CLI and the real shim.
        rc, _, _, _ = recorder.command(
            "reviewmeta-expose",
            [
                str(state / "bin/osdk"),
                "config",
                "set",
                "-g",
                "shims.conda:reviewmeta.expose",
                "extra",
            ],
            env,
            cwd=state / "work",
        )
        recorder.check("reviewmeta: expose extra exits 0", rc == 0, f"rc={rc}")
        rc, _, _, _ = recorder.command(
            "reviewmeta-reshim-expose",
            [str(state / "bin/osdk"), "reshim"],
            env,
            cwd=state / "work",
            timeout=300,
        )
        recorder.check("reviewmeta: reshim after expose exits 0", rc == 0, f"rc={rc}")
        extra_shim = state / "osdk/data/shims/extra"
        recorder.check(
            "reviewmeta: expose generates the extra shim",
            extra_shim.is_symlink(),
            str(extra_shim),
        )
        if extra_shim.is_symlink():
            rc, out, err, _ = recorder.command(
                "reviewmeta-exposed-extra",
                [str(extra_shim)],
                env,
                cwd=state / "work",
                timeout=120,
            )
            recorder.check(
                "reviewmeta: the exposed extra shim runs",
                rc == 0 and "extra-1.0.0" in out,
                (out + err).strip()[:200],
            )
        for name in ("othertool", "reviewmeta"):
            recorder.check(
                f"reviewmeta: expose does not widen {name}",
                not (state / "osdk/data/shims" / name).exists(),
                str(state / "osdk/data/shims" / name),
            )

        # Exclude reclaims the owned component command through the real CLI.
        rc, _, _, _ = recorder.command(
            "reviewmeta-exclude",
            [
                str(state / "bin/osdk"),
                "config",
                "set",
                "-g",
                "shims.conda:reviewmeta.exclude",
                "metacmd",
            ],
            env,
            cwd=state / "work",
        )
        recorder.check("reviewmeta: exclude metacmd exits 0", rc == 0, f"rc={rc}")
        rc, _, _, _ = recorder.command(
            "reviewmeta-reshim-exclude",
            [str(state / "bin/osdk"), "reshim"],
            env,
            cwd=state / "work",
            timeout=300,
        )
        recorder.check("reviewmeta: reshim after exclude exits 0", rc == 0, f"rc={rc}")
        recorder.check(
            "reviewmeta: exclude reclaims the metacmd shim",
            not (state / "osdk/data/shims/metacmd").exists(),
            str(state / "osdk/data/shims/metacmd"),
        )
        recorder.check(
            "reviewmeta: exclude leaves the exposed extra shim",
            extra_shim.is_symlink(),
            str(extra_shim),
        )
    finally:
        finish_fixture_tool(recorder, "reviewmeta", server, log)

    # --- reverse: the component extracts first ------------------------------
    state, env, server, log = install_fixture_tool(
        recorder, root, osdk, shim, server_root, "reviewrev"
    )
    try:
        spec = "conda:reviewrev[with='reviewrev-core']@1.0.0"
        use_and_reshim(state, env, "reviewrev", spec)
        order = archive_order(log)
        recorder.note(f"reviewrev archive order: {order}")
        recorder.check(
            "reverse: the component extracts before the main package",
            "reviewrev-core-1.0.0-0.tar.bz2" in order
            and "reviewrev-1.0.0-0.tar.bz2" in order
            and order.index("reviewrev-core-1.0.0-0.tar.bz2")
            < order.index("reviewrev-1.0.0-0.tar.bz2"),
            f"order={order}",
        )
        published, withheld, _ = where_bins(state, env, "reviewrev", "conda:reviewrev")
        recorder.check(
            "reviewrev publishes revcmd", published == ["revcmd"], f"published={published}"
        )
        for name in ("othertool", "reviewmeta"):
            recorder.check(
                f"reviewrev withholds {name}", name in withheld, f"withheld={withheld}"
            )
        prefix = record_prefix(recorder, state, "reviewrev")
        if prefix is not None:
            paths = json.loads((prefix / ".osdk-conda-paths.json").read_text())
            recorder.check(
                "reverse ownership equals the forward shape",
                paths == ["bin/README", "bin/revcmd"],
                f"{paths}",
            )
            assert_shim_serves_prefix(
                state, env, prefix, "revcmd", "reviewrev-revcmd", "reviewrev"
            )
    finally:
        finish_fixture_tool(recorder, "reviewrev", server, log)

    # --- control: a main package with a real command is not widened ---------
    state, env, server, log = install_fixture_tool(
        recorder, root, osdk, shim, server_root, "reviewcontrol"
    )
    try:
        use_and_reshim(state, env, "reviewcontrol", "conda:reviewcontrol@1.0.0")
        published, withheld, _ = where_bins(
            state, env, "reviewcontrol", "conda:reviewcontrol@1.0.0"
        )
        recorder.check(
            "reviewcontrol publishes its own command",
            published == ["owncmd"],
            f"published={published}",
        )
        recorder.check(
            "reviewcontrol withholds the component command",
            "metacmd" in withheld,
            f"withheld={withheld}",
        )
        prefix = record_prefix(recorder, state, "reviewcontrol")
        if prefix is not None:
            owned = manifest_ownership(prefix)
            recorder.check(
                "reviewcontrol owns owncmd",
                owned.get("owncmd") is True,
                f"owned={owned.get('owncmd')}",
            )
            recorder.check(
                "reviewcontrol does not own metacmd",
                owned.get("metacmd") is False,
                f"owned={owned.get('metacmd')}",
            )
            recorder.check(
                "the component binary exists in the prefix",
                (prefix / "bin/metacmd").is_file(),
                str(prefix / "bin/metacmd"),
            )
            recorder.check(
                "the component has no shim",
                not (state / "osdk/data/shims/metacmd").exists(),
                str(state / "osdk/data/shims/metacmd"),
            )
            assert_shim_serves_prefix(
                state, env, prefix, "owncmd", "owncmd-1.0.0", "reviewcontrol"
            )
    finally:
        finish_fixture_tool(recorder, "reviewcontrol", server, log)

    # --- Known(empty): the package was seen but shipped no paths record -----
    state, env, server, log = install_fixture_tool(
        recorder, root, osdk, shim, server_root, "reviewempty"
    )
    try:
        use_and_reshim(state, env, "reviewempty", "conda:reviewempty@1.0.0")
        published, withheld, _ = where_bins(
            state, env, "reviewempty", "conda:reviewempty@1.0.0"
        )
        recorder.check(
            "Known(empty) keeps the complete publication set",
            published == [] and sorted(withheld) == ["othertool", "reviewmeta"],
            f"published={published} withheld={withheld}"
        )
        for name in ("othertool", "reviewmeta"):
            recorder.check(
                f"Known(empty) withholds {name}", name in withheld, f"withheld={withheld}"
            )
        prefix = record_prefix(recorder, state, "reviewempty", tag="forward")
        if prefix is not None:
            paths = json.loads((prefix / ".osdk-conda-paths.json").read_text())
            recorder.check(
                "Known(empty) writes an empty ownership record, not Unknown",
                paths == [],
                f"{paths}",
            )
            owned = manifest_ownership(prefix)
            for name in ("othertool", "reviewmeta"):
                recorder.check(
                    f"Known(empty) manifest withholds {name}",
                    owned.get(name) is False,
                    f"owned={owned.get(name)}",
                )
            recorder.check(
                "Known(empty) generates no shims",
                list((state / "osdk/data/shims").iterdir()) == [],
                str(state / "osdk/data/shims"),
            )
            bins = json.loads((prefix / ".osdk-install.json").read_text())["bins"]
            for name in ("othertool", "reviewmeta"):
                recorder.check(
                    f"main-omit-forward: manifest keeps {name} at its own bin path",
                    any(
                        bin["name"] == name
                        and bin["path"] == f"bin/{name}"
                        and bin.get("owned", True) is False
                        for bin in bins
                    ),
                    f"bins={bins}",
                )
                rc, out, _, timed_out = recorder.command(
                    f"reviewempty-forward-{name}-withheld",
                    [str(state / "osdk/data/shims" / name)],
                    env,
                    cwd=state / "work",
                )
                recorder.check(
                    f"main-omit-forward: running the missing {name} shim fails",
                    rc is not None and rc != 0 and not timed_out and out == "",
                    f"rc={rc} out={out.strip()[:120]}",
                )
    finally:
        finish_fixture_tool(recorder, "reviewempty", server, log)

    # --- Known(empty) reverse: a legal `with` extracts the dependency first --
    # The main package omits `info/paths.json`. Reading the shared prefix here
    # would pick up `otherdep`'s record and publish its commands as the main
    # package's own; the record has to come from the main package's archive.
    state, env, server, log = install_fixture_tool(
        recorder,
        root,
        osdk,
        shim,
        server_root,
        "reviewempty",
        state_name="reviewempty-reverse",
    )
    try:
        spec = "conda:reviewempty[with='otherdep']@1.0.0"
        use_and_reshim(state, env, "reviewempty-reverse", spec)
        order = archive_order(log)
        recorder.note(f"reviewempty-reverse archive order: {order}")
        recorder.check(
            "reverse Known(empty): the dependency extracts before the main package",
            "otherdep-1.0.0-0.tar.bz2" in order
            and "reviewempty-1.0.0-0.tar.bz2" in order
            and order.index("otherdep-1.0.0-0.tar.bz2")
            < order.index("reviewempty-1.0.0-0.tar.bz2"),
            f"order={order}",
        )
        published, withheld, _ = where_bins(
            state, env, "reviewempty-reverse", "conda:reviewempty"
        )
        recorder.check(
            "reverse Known(empty) keeps the complete publication set",
            published == [] and sorted(withheld) == ["othertool", "reviewmeta"],
            f"published={published} withheld={withheld}",
        )
        for name in ("othertool", "reviewmeta"):
            recorder.check(
                f"reverse Known(empty) withholds {name}",
                name in withheld,
                f"withheld={withheld}",
            )
        prefix = record_prefix(recorder, state, "reviewempty", tag="reverse")
        if prefix is not None:
            paths = json.loads((prefix / ".osdk-conda-paths.json").read_text())
            recorder.check(
                "reverse Known(empty) still writes an empty ownership record",
                paths == [],
                f"{paths}",
            )
            owned = manifest_ownership(prefix)
            for name in ("othertool", "reviewmeta"):
                recorder.check(
                    f"reverse Known(empty) manifest withholds {name}",
                    owned.get(name) is False,
                    f"owned={owned.get(name)}",
                )
            recorder.check(
                "reverse Known(empty) generates no shims",
                list((state / "osdk/data/shims").iterdir()) == [],
                str(state / "osdk/data/shims"),
            )
            bins = json.loads((prefix / ".osdk-install.json").read_text())["bins"]
            for name in ("othertool", "reviewmeta"):
                recorder.check(
                    f"main-omit-reverse: manifest keeps {name} at its own bin path",
                    any(
                        bin["name"] == name
                        and bin["path"] == f"bin/{name}"
                        and bin.get("owned", True) is False
                        for bin in bins
                    ),
                    f"bins={bins}",
                )
                rc, out, _, timed_out = recorder.command(
                    f"reviewempty-reverse-{name}-withheld",
                    [str(state / "osdk/data/shims" / name)],
                    env,
                    cwd=state / "work",
                )
                recorder.check(
                    f"main-omit-reverse: running the missing {name} shim fails",
                    rc is not None and rc != 0 and not timed_out and out == "",
                    f"rc={rc} out={out.strip()[:120]}",
                )
    finally:
        finish_fixture_tool(recorder, "reviewempty-reverse", server, log)

    # The same record-less component in both orders, with separate state.
    # A legal explicit component root reverses the solver's extraction order.
    for label, spec, dependency_first in (
        ("reviewchild", "conda:reviewchild@1.0.0", True),
        ("reviewchild-first", "conda:reviewchild[with='reviewchild-core']@1.0.0", False),
    ):
        state, env, server, log = install_fixture_tool(
            recorder, root, osdk, shim, server_root, "reviewchild", state_name=label
        )
        try:
            use_and_reshim(state, env, label, spec)
            order = archive_order(log)
            recorder.note(f"{label} archive order: {order}")
            recorder.check(
                f"{label}: expected component/dependency extraction order",
                "zzother-1.0.0-0.tar.bz2" in order
                and "reviewchild-core-1.0.0-0.tar.bz2" in order
                and (
                    order.index("zzother-1.0.0-0.tar.bz2")
                    < order.index("reviewchild-core-1.0.0-0.tar.bz2")
                ) == dependency_first,
                f"order={order}",
            )
            published, withheld, _ = where_bins(
                state, env, label, "conda:reviewchild"
            )
            recorder.check(
                f"{label}: component-omit keeps the complete publication set",
                published == []
                and sorted(withheld) == ["childcmd", "reviewchild", "reviewchild2", "zzcmd"],
                f"published={published} withheld={withheld}",
            )
            for name in ("childcmd", "zzcmd", "reviewchild"):
                recorder.check(
                    f"component-omit withholds {name}",
                    name in withheld,
                    f"withheld={withheld}",
                )
            prefix = record_prefix(recorder, state, "reviewchild", tag=label)
            if prefix is not None:
                paths = json.loads((prefix / ".osdk-conda-paths.json").read_text())
                recorder.check(
                    "component-omit owns only the main package's own paths",
                    paths == ["bin/README"],
                    f"{paths}",
                )
                owned = manifest_ownership(prefix)
                for name in ("childcmd", "zzcmd", "reviewchild"):
                    recorder.check(
                        f"component-omit manifest withholds {name}",
                        owned.get(name) is False,
                        f"owned={owned.get(name)}",
                    )
                bins = json.loads((prefix / ".osdk-install.json").read_text())["bins"]
                for name in ("childcmd", "zzcmd", "reviewchild", "reviewchild2"):
                    recorder.check(
                        f"{label}: manifest keeps {name} at its own bin path",
                        any(
                            bin["name"] == name
                            and bin["path"] == f"bin/{name}"
                            and bin.get("owned", True) is False
                            for bin in bins
                        ),
                        f"bins={bins}",
                    )
                recorder.check(
                    "component-omit generates no shims",
                    list((state / "osdk/data/shims").iterdir()) == [],
                    str(state / "osdk/data/shims"),
                )
                rc, out, _, timed_out = recorder.command(
                    f"{label}-childcmd-withheld",
                    [str(state / "osdk/data/shims" / "childcmd")],
                    env,
                    cwd=state / "work",
                )
                recorder.check(
                    "component-omit: running the missing childcmd shim fails",
                    rc is not None and rc != 0 and not timed_out
                    and "reviewchild-childcmd" not in out,
                    f"rc={rc} out={out.strip()[:120]}",
                )
        finally:
            finish_fixture_tool(recorder, label, server, log)

    # --- the same shape, but the component ships its record -----------------
    state, env, server, log = install_fixture_tool(
        recorder, root, osdk, shim, server_root, "reviewchild2"
    )
    try:
        spec = "conda:reviewchild2@1.0.0"
        use_and_reshim(state, env, "reviewchild2", spec)
        order = archive_order(log)
        recorder.note(f"reviewchild2 archive order: {order}")
        recorder.check(
            "component-record: the dependency extracts before the component",
            "zzother-1.0.0-0.tar.bz2" in order
            and "reviewchild2-core-1.0.0-0.tar.bz2" in order
            and order.index("zzother-1.0.0-0.tar.bz2")
            < order.index("reviewchild2-core-1.0.0-0.tar.bz2"),
            f"order={order}",
        )
        published, withheld, _ = where_bins(
            state, env, "reviewchild2", "conda:reviewchild2"
        )
        recorder.check(
            "component-record publishes the component command",
            published == ["child2cmd"],
            f"published={published}",
        )
        for name in ("zzcmd", "reviewchild2"):
            recorder.check(
                f"component-record withholds {name}",
                name in withheld,
                f"withheld={withheld}",
            )
        prefix = record_prefix(recorder, state, "reviewchild2")
        if prefix is not None:
            paths = json.loads((prefix / ".osdk-conda-paths.json").read_text())
            recorder.check(
                "component-record owns the main and component paths",
                paths == ["bin/README", "bin/child2cmd"],
                f"{paths}",
            )
            assert_shim_serves_prefix(
                state,
                env,
                prefix,
                "child2cmd",
                "reviewchild2-child2cmd",
                "reviewchild2",
            )
            for name in ("zzcmd", "reviewchild2"):
                recorder.check(
                    f"the withheld {name} has no shim",
                    not (state / "osdk/data/shims" / name).exists(),
                    str(state / "osdk/data/shims" / name),
                )
    finally:
        finish_fixture_tool(recorder, "reviewchild2", server, log)

    recorder.note(
        "\nUnknown ownership is not reachable through the real CLI: the solver "
        "always includes the requested package, so the capture always sees it. "
        "The unit test materialize_without_the_main_record_stays_unknown covers "
        "that fallback in-process."
    )


def self_test() -> int:
    root = Path(tempfile.mkdtemp(prefix="osdk-conda-metapackage-selftest-"))
    recorder = Recorder("self-test", root)
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}
    try:
        rc, _, _, _ = recorder.command(
            "exit7", [sys.executable, "-c", "import sys; sys.exit(7)"], env, cwd=root, timeout=60
        )
        captured_rc = rc == 7
        before = recorder.failures
        recorder.check("deliberately false assertion", False)
        captured_assertion = recorder.failures == before + 1

        # Negative self-test: one command fails while the others are correct.
        # Per-command verification must turn red for exactly the bad one; a
        # merged-output check would miss it. Two checks fail for the bad name
        # (rc and version), none for the good names.
        before = recorder.failures
        results = []
        for name, code in (
            ("selftest-good-a", "echo 8.0.33"),
            ("selftest-bad", "exit 7"),
            ("selftest-good-b", "echo 8.0.33"),
        ):
            rc, out, err, _ = recorder.command(
                name,
                ["/bin/bash", "--noprofile", "--norc", "-c", code],
                env,
                cwd=root,
                timeout=60,
            )
            results.append((name, rc, out, err, False))
        assert_versions(recorder, results, "8.0.33")
        isolated_failure = recorder.failures == before + 2

        recorder.flush()
        ok = captured_rc and captured_assertion and isolated_failure
        recorder.note(
            "\nself-test: "
            f"exit7_captured={captured_rc} "
            f"false_assertion_captured={captured_assertion} "
            f"single_command_failure_captured={isolated_failure}"
        )
        if ok:
            print(
                "self-test passed: the recorder captured exit 7, a failed "
                "assertion, and one bad command among correct ones"
            )
            return 0
        print("self-test FAILED: the recorder did not capture a failure", file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(root, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("osdk", nargs="?", help="path to the osdk binary under test")
    parser.add_argument(
        "--shim",
        type=Path,
        help="path to osdk-shim (defaults to a sibling of the osdk binary)",
    )
    parser.add_argument(
        "--expect",
        choices=("fixed", "broken"),
        default="fixed",
        help="which behaviour to assert (broken reproduces the pre-fix result)",
    )
    parser.add_argument(
        "--group",
        choices=("mysql", "postgresql", "fixture", "legacy", "legacy-scope", "both"),
        default="both",
        help=(
            "which behaviour to drive; `fixture` serves an offline local channel "
            "through the real CLI and the real osdk-shim; `legacy` installs with "
            "a pre-fix binary and proves a forced reinstall updates the same "
            "prefix; `legacy-scope` proves a project override does not retarget "
            "that reinstall when the original channels/with are carried "
            "explicitly; `both` runs mysql, postgresql and fixture"
        ),
    )
    parser.add_argument(
        "--legacy-osdk",
        type=Path,
        help=(
            "pre-fix osdk for the legacy group (defaults to the pinned 0.0.15 "
            "release)"
        ),
    )
    parser.add_argument(
        "--legacy-shim",
        type=Path,
        help="pre-fix osdk-shim for the legacy group (defaults to the pinned release)",
    )
    parser.add_argument(
        "--artifacts", type=Path, help="directory for the full per-command record"
    )
    parser.add_argument(
        "--self-test", action="store_true", help="prove the recorder catches failures"
    )
    args = parser.parse_args()

    if args.self_test:
        return self_test()

    if not args.osdk:
        parser.error("osdk is required unless --self-test is used")
    osdk = Path(args.osdk).resolve()
    if not os.access(osdk, os.X_OK):
        print(f"not executable: {osdk}", file=sys.stderr)
        return 2
    shim = (args.shim or osdk.with_name("osdk-shim")).resolve()
    if not os.access(shim, os.X_OK):
        print(f"not executable: {shim} (pass --shim)", file=sys.stderr)
        return 2

    groups = (
        ["mysql", "postgresql", "fixture"]
        if args.group == "both"
        else [args.group]
    )
    if any(name.startswith("legacy") for name in groups) and args.expect != "fixed":
        parser.error("the legacy groups only assert the fixed behaviour")
    if "fixture" in groups and args.expect != "fixed":
        parser.error("the fixture group only asserts the fixed behaviour")
    base = args.artifacts or Path(tempfile.mkdtemp(prefix="osdk-conda-metapackage-"))
    base.mkdir(parents=True, exist_ok=True)
    failures = 0
    summaries = []
    for group in groups:
        root = Path(tempfile.mkdtemp(prefix=f"osdk-conda-metapackage-{group}-"))
        recorder = Recorder(group, base / group)
        try:
            if group == "mysql":
                mysql_group(recorder, root, osdk, shim, args.expect)
            elif group == "postgresql":
                postgresql_group(recorder, root, osdk, shim, args.expect)
            elif group == "fixture":
                fixture_group(recorder, root, osdk, shim)
            elif group == "legacy-scope":
                legacy_scope_group(recorder, root, osdk, shim)
            else:
                if args.legacy_osdk is not None and args.legacy_shim is not None:
                    legacy_osdk = args.legacy_osdk.resolve()
                    legacy_shim = args.legacy_shim.resolve()
                else:
                    legacy_osdk, legacy_shim = ensure_legacy_binaries(root)
                for binary in (legacy_osdk, legacy_shim):
                    if not os.access(binary, os.X_OK):
                        raise SystemExit(f"not executable: {binary}")
                legacy_group(
                    recorder, root, osdk, shim, legacy_osdk, legacy_shim
                )
        finally:
            recorder.flush()
            summaries.append(
                {
                    "group": group,
                    "root": str(root),
                    "failures": recorder.failures,
                }
            )
            shutil.rmtree(root, ignore_errors=True)
        failures += recorder.failures

    (base / "summary.json").write_text(
        json.dumps(
            {
                "expect": args.expect,
                "osdk": str(osdk),
                "osdk_sha256": sha256(osdk),
                "shim": str(shim),
                "shim_sha256": sha256(shim),
                "groups": summaries,
                "failures": failures,
            },
            indent=2,
        )
        + "\n"
    )
    if failures:
        print(f"\n{failures} check(s) failed")
        return 1
    print(f"\nall checks passed ({args.expect})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
