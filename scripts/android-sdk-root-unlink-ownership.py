#!/usr/bin/env python3
"""Loopback regression sample for the Android SDK-root unlink ownership bug.

Measured at 6dd257e0: with platform-tools 36.0.2 and 37.0.1 both installed and
the shared ``platform-tools`` entry pointing at 37.0.1, uninstalling 36.0.2
removed that entry. The newer payload stayed complete, but
``<sdk>/platform-tools/adb version`` began failing with ENOENT.

The sample installs from a local HTTP repository (no Google network, no sudo)
into throwaway HOME/OSDK/ecosystem directories. It supports two scenarios:

* ``dual``   -- install 36.0.2 then 37.0.1, uninstall 36.0.2.
* ``single`` -- install only 36.0.2, uninstall it.

``--expect broken`` asserts the pre-fix behaviour, ``--expect fixed`` the
corrected one. Run the same script against a binary built from the baseline
commit and one built from the fix; each run is self-contained.

Every command's real exit code, stdout and stderr are captured, and the shared
entry is checked with lstat/realpath plus by actually executing the shared adb.
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import io
import os
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import zipfile
from pathlib import Path

MANIFEST = """<?xml version="1.0" ?>
<ns2:sdk-repository xmlns:ns2="http://schemas.android.com/sdk/android/repo/repository2/04">
  <license id="android-sdk-license" type="text">fixture terms</license>
  <remotePackage path="platform-tools">
    <revision><major>36</major><minor>0</minor><micro>2</micro></revision>
    <display-name>Android SDK Platform-Tools 36.0.2</display-name>
    <uses-license ref="android-sdk-license"/>
    <channelRef ref="channel-0"/>
    <archives>
      <archive>
        <complete>
          <size>{size36}</size>
          <checksum type="sha1">{sha36}</checksum>
          <url>platform-tools_r36.0.2-linux.zip</url>
        </complete>
        <host-os>linux</host-os>
      </archive>
    </archives>
  </remotePackage>
  <remotePackage path="platform-tools">
    <revision><major>37</major><minor>0</minor><micro>1</micro></revision>
    <display-name>Android SDK Platform-Tools 37.0.1</display-name>
    <uses-license ref="android-sdk-license"/>
    <channelRef ref="channel-0"/>
    <archives>
      <archive>
        <complete>
          <size>{size37}</size>
          <checksum type="sha1">{sha37}</checksum>
          <url>platform-tools_r37.0.1-linux.zip</url>
        </complete>
        <host-os>linux</host-os>
      </archive>
    </archives>
  </remotePackage>
</ns2:sdk-repository>
"""


def build_zip(version: str) -> bytes:
    """A platform-tools archive whose adb prints a version marker."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        adb = f"#!/bin/sh\necho fixture adb {version}\n"
        info = zipfile.ZipInfo("platform-tools/adb")
        info.external_attr = 0o755 << 16
        archive.writestr(info, adb)
        props = (
            f"Pkg.Revision={version}\n"
            "Pkg.Desc=Android SDK Platform-Tools\n"
            "Pkg.SourceUrl=https://dl.google.com/android/repository/repository2-4.xml\n"
        )
        archive.writestr("platform-tools/source.properties", props)
    return buffer.getvalue()


class Fixture:
    def __init__(self) -> None:
        self.archives = {
            "platform-tools_r36.0.2-linux.zip": build_zip("36.0.2"),
            "platform-tools_r37.0.1-linux.zip": build_zip("37.0.1"),
        }
        sha36 = hashlib.sha1(self.archives["platform-tools_r36.0.2-linux.zip"]).hexdigest()
        sha37 = hashlib.sha1(self.archives["platform-tools_r37.0.1-linux.zip"]).hexdigest()
        self.manifest = MANIFEST.format(
            size36=len(self.archives["platform-tools_r36.0.2-linux.zip"]),
            size37=len(self.archives["platform-tools_r37.0.1-linux.zip"]),
            sha36=sha36,
            sha37=sha37,
        ).encode()


class Handler(http.server.BaseHTTPRequestHandler):
    fixture: Fixture

    def log_message(self, *_args) -> None:  # keep the sample output readable
        pass

    def do_HEAD(self) -> None:  # noqa: N802 (http.server API)
        self._serve(head_only=True)

    def do_GET(self) -> None:  # noqa: N802 (http.server API)
        self._serve(head_only=False)

    def _serve(self, head_only: bool) -> None:
        path = self.path.split("?", 1)[0].lstrip("/")
        if path == "repository2-4.xml":
            body = self.fixture.manifest
        elif path in self.fixture.archives:
            body = self.fixture.archives[path]
        else:
            # Generations above the current one are expected to 404; osdk
            # descends until one parses.
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if not head_only:
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def run(cmd, env, cwd=None):
    completed = subprocess.run(
        cmd,
        env=env,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    return completed.returncode, completed.stdout, completed.stderr


class Recorder:
    def __init__(self, label: str, log_path: Path) -> None:
        self.label = label
        self.lines: list[str] = []
        self.log_path = log_path
        self.failures = 0

    def note(self, text: str) -> None:
        print(text)
        self.lines.append(text)

    def command(self, label: str, cmd, env, cwd=None):
        rc, out, err = run(cmd, env, cwd)
        self.note(f"\n$ {' '.join(cmd)}")
        self.note(f"[rc={rc}]")
        if out:
            self.note(out.rstrip())
        if err:
            self.note("--- stderr ---")
            self.note(err.rstrip())
        return rc, out, err

    def check(self, label: str, ok: bool, detail: str = "") -> None:
        status = "ok  " if ok else "FAIL"
        suffix = f" ({detail})" if detail else ""
        self.note(f"  [{status}] {self.label}: {label}{suffix}")
        if not ok:
            self.failures += 1

    def flush(self) -> None:
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self.log_path.write_text("\n".join(self.lines) + "\n")


def environment(root: Path, port: int) -> dict[str, str]:
    """A fully isolated environment: HOME, OSDK dirs and ecosystem caches."""
    home = root / "home"
    dirs = {
        "HOME": home,
        "XDG_DATA_HOME": home / ".local/share",
        "XDG_CACHE_HOME": home / ".cache",
        "XDG_CONFIG_HOME": home / ".config",
        "OSDK_DATA_DIR": root / "osdk/data",
        "OSDK_CACHE_DIR": root / "osdk/cache",
        "OSDK_CONFIG_DIR": root / "osdk/config",
        "OSDK_STORE_DIR": root / "osdk/store",
        "CARGO_HOME": root / "cargo",
        "RUSTUP_HOME": root / "rustup",
        "npm_config_cache": root / "npm-cache",
        "PNPM_HOME": root / "pnpm",
        "PIP_CACHE_DIR": root / "pip-cache",
        "UV_CACHE_DIR": root / "uv-cache",
        "GOPATH": root / "go",
        "GOCACHE": root / "go-build",
        "CONDA_PKGS_DIRS": root / "conda-pkgs",
        "NO_PROXY": "127.0.0.1,localhost",
        "no_proxy": "127.0.0.1,localhost",
    }
    for path in dirs.values():
        if isinstance(path, Path):
            path.mkdir(parents=True, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("OSDK_")}
    env.update({k: str(v) for k, v in dirs.items()})
    env["OSDK_YES"] = "true"
    # Keep the fixture traffic on loopback even if the host has a proxy: the
    # local repository is not reachable through one.
    for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        env.pop(key, None)
    return env


def write_source_config(env: dict[str, str], port: int) -> None:
    config = Path(env["OSDK_CONFIG_DIR"]) / "config.toml"
    config.write_text(
        "[sources.android-platform-tools]\n"
        'pin = "loopback"\n'
        'disable = ["google", "tencent"]\n'
        "\n"
        "[[sources.android-platform-tools.custom]]\n"
        'id = "loopback"\n'
        'kind = "custom"\n'
        f'download_url = "http://127.0.0.1:{port}/"\n'
        "priority = 0\n"
    )


def link_state(shared: Path) -> dict[str, object]:
    return {
        "lexists": os.path.lexists(shared),
        "islink": os.path.islink(shared),
        "exists": os.path.exists(shared),
        "realpath": os.path.realpath(shared),
    }


def adb_version(adb: Path, env: dict[str, str], cwd: Path):
    """Run the adb payload directly, returning (rc, stdout, stderr, error)."""
    if not adb.exists():
        return None, "", "", "missing"
    try:
        rc, out, err = run([str(adb), "version"], env, cwd=cwd)
        return rc, out, err, ""
    except OSError as error:
        return None, "", "", str(error)


def scenario(
    osdk: str,
    name: str,
    expect: str,
    root: Path,
    port: int,
    recorder: Recorder,
) -> None:
    env = environment(root, port)
    write_source_config(env, port)
    sdk = Path(env["OSDK_DATA_DIR"]) / "installs/android-sdk"
    shared = sdk / "platform-tools"
    installs = Path(env["OSDK_DATA_DIR"]) / "installs/android-platform-tools"
    payload_old = installs / "36.0.2"
    payload_new = installs / "37.0.1"
    # Run from an empty directory so the checkout's own osdk.toml is not read as
    # the project config (it would demand trust and change resolution).
    work = root / "work"
    work.mkdir(parents=True, exist_ok=True)

    recorder.note(f"\n===== scenario: {name} (expect {expect}) =====")
    recorder.note(f"root: {root}")
    recorder.note(f"osdk: {osdk}")

    rc, out, _ = recorder.command(
        "install 36.0.2",
        [osdk, "install", "android-platform-tools@36.0.2", "-o", "accept-licenses=true"],
        env,
        cwd=work,
    )
    recorder.check("install 36.0.2 exits 0", rc == 0, f"rc={rc}")
    if name == "dual":
        rc, _, _ = recorder.command(
            "install 37.0.1",
            [osdk, "install", "android-platform-tools@37.0.1", "-o", "accept-licenses=true"],
            env,
            cwd=work,
        )
        recorder.check("install 37.0.1 exits 0", rc == 0, f"rc={rc}")

    rc, out, _ = recorder.command(
        "list before uninstall", [osdk, "list", "android-platform-tools"], env, cwd=work
    )
    recorder.note("--- sdk-root show before uninstall ---")
    recorder.command(
        "sdk-root show before", [osdk, "android", "sdk-root", "show"], env, cwd=work
    )
    before = link_state(shared)
    recorder.note(f"shared before: {before}")
    active = "37.0.1" if name == "dual" else "36.0.2"
    adb = shared / "adb"
    adb_rc, adb_out, adb_err, adb_error = adb_version(adb, env, work)
    recorder.note(f"shared adb before: rc={adb_rc} out={adb_out.strip()!r} err={adb_error or adb_err.strip()!r}")
    recorder.check("shared entry is a link before uninstall", bool(before["islink"]))
    recorder.check(
        "shared entry resolves before uninstall", bool(before["exists"]), str(before["realpath"])
    )
    recorder.check(
        f"shared adb reports {active} before uninstall",
        adb_rc == 0 and f"fixture adb {active}" in adb_out,
        f"rc={adb_rc}",
    )

    rc, _, _ = recorder.command(
        "uninstall 36.0.2",
        [osdk, "uninstall", "android-platform-tools@36.0.2", "--yes"],
        env,
        cwd=work,
    )
    recorder.check("uninstall exits 0", rc == 0, f"rc={rc}")

    rc, out, _ = recorder.command(
        "list after uninstall", [osdk, "list", "android-platform-tools"], env, cwd=work
    )
    recorder.note("--- sdk-root show after uninstall ---")
    recorder.command(
        "sdk-root show after", [osdk, "android", "sdk-root", "show"], env, cwd=work
    )
    after = link_state(shared)
    recorder.note(f"shared after: {after}")
    recorder.check("old payload removed", not payload_old.exists())
    if name == "dual":
        recorder.check(
            "new payload still complete",
            (payload_new / "adb").is_file() and (payload_new / ".osdk-complete").is_file(),
        )
        new_rc, new_out, new_err, new_error = adb_version(payload_new / "adb", env, work)
        recorder.note(
            f"new payload adb after: rc={new_rc} out={new_out.strip()!r} err={new_error or new_err.strip()!r}"
        )
        recorder.check(
            "new payload still runs",
            new_rc == 0 and "fixture adb 37.0.1" in new_out,
            f"rc={new_rc}",
        )
        shared_rc, shared_out, shared_err, shared_error = adb_version(shared / "adb", env, work)
        recorder.note(
            "shared adb after: "
            f"rc={shared_rc} out={shared_out.strip()!r} err={shared_error or shared_err.strip()!r}"
        )
        if expect == "fixed":
            recorder.check("inventory keeps only 37.0.1", "37.0.1" in out and "36.0.2" not in out)
            recorder.check("shared entry survives", bool(after["lexists"]))
            recorder.check("shared entry is still a link", bool(after["islink"]))
            recorder.check(
                "shared entry still points at 37.0.1",
                Path(str(after["realpath"])) == payload_new.resolve(),
                str(after["realpath"]),
            )
            recorder.check(
                "shared adb still reports 37.0.1",
                shared_rc == 0 and "fixture adb 37.0.1" in shared_out,
                f"rc={shared_rc}",
            )
        else:  # broken baseline: the entry is gone even though the payload is fine
            recorder.check("inventory keeps only 37.0.1", "37.0.1" in out and "36.0.2" not in out)
            recorder.check("shared entry was wrongly removed", not after["lexists"])
            recorder.check(
                "shared adb no longer runs",
                shared_rc is None or shared_rc != 0,
                f"rc={shared_rc}",
            )
    else:  # single version
        recorder.check("inventory is empty", "android-platform-tools" not in out)
        recorder.check("SDK root survives", sdk.is_dir())
        recorder.check("shared entry is gone", not after["lexists"])
        recorder.check("no dangling adb left behind", not (shared / "adb").exists())


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("osdk", help="path to the osdk binary under test")
    parser.add_argument(
        "--expect",
        choices=("fixed", "broken"),
        default="fixed",
        help="which behaviour to assert (broken reproduces the pre-fix bug)",
    )
    parser.add_argument(
        "--scenario", choices=("dual", "single", "both"), default="both"
    )
    parser.add_argument(
        "--artifacts", type=Path, help="directory to write the full run log into"
    )
    args = parser.parse_args()

    osdk = str(Path(args.osdk).resolve())
    if not os.access(osdk, os.X_OK):
        print(f"not executable: {osdk}", file=sys.stderr)
        return 2

    fixture = Fixture()
    Handler.fixture = fixture
    server = Server(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    names = ["dual", "single"] if args.scenario == "both" else [args.scenario]
    failures = 0
    try:
        for name in names:
            root = Path(tempfile.mkdtemp(prefix=f"osdk-android-unlink-{name}-"))
            recorder = Recorder(name, (args.artifacts or root) / f"{name}.log")
            try:
                scenario(osdk, name, args.expect, root, port, recorder)
            finally:
                recorder.flush()
                shutil.rmtree(root, ignore_errors=True)
            failures += recorder.failures
    finally:
        server.shutdown()
        server.server_close()

    if failures:
        print(f"\n{failures} check(s) failed")
        return 1
    print(f"\nall checks passed ({args.expect})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
