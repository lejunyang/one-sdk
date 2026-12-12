#!/usr/bin/env python3
"""Real Linux npm and pnpm shims: global mode, lifecycle permissions and updates.

Supply a built --shim, a real --node binary, --npm-root (npm 12), and a new
--work-dir. Add --pnpm-root (pnpm 11) for pnpm policy checks.
Each case copies the tools and uses fresh SDK, HOME and npm state.
"""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tarfile
import time
import unittest


NAME = "osdk-global-mode-fixture"
PLACEHOLDER = b"#!/bin/sh\necho placeholder\n"


class GlobalMode(unittest.TestCase):
    def setUp(self):
        self.root = self.work / self._testMethodName
        self.root.mkdir()
        self.env = {"PATH": os.defpath, "LC_ALL": "C.UTF-8", "OSDK_LANG": "en"}
        for key, directory in {
            "HOME": "home", "OSDK_CONFIG_DIR": "config", "OSDK_DATA_DIR": "data",
            "OSDK_CACHE_DIR": "cache", "OSDK_STORE_DIR": "store",
            "OSDK_INSTALL_DIR": "installs", "CARGO_HOME": "cargo",
            "RUSTUP_HOME": "rustup", "CARGO_TARGET_DIR": "target", "TMPDIR": "tmp",
            "XDG_CONFIG_HOME": "xdg-config", "XDG_DATA_HOME": "xdg-data",
            "XDG_CACHE_HOME": "xdg-cache", "XDG_STATE_HOME": "xdg-state",
            "npm_config_cache": "npm-cache", "PNPM_HOME": "pnpm-home",
            "pnpm_config_store_dir": "pnpm-store",
        }.items():
            path = self.root / directory
            path.mkdir()
            self.env[key] = str(path)
        self.env["USERPROFILE"] = self.env["HOME"]
        self.env["TMP"] = self.env["TEMP"] = self.env["TMPDIR"]
        guard = self.root / "loopback-only.cjs"
        guard.write_text("""const net = require('net');
const connect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function(...args) {
  const options = args[0];
  const host = typeof options === 'object'
    ? (Array.isArray(options) ? options[0]?.host : options.host) : args[1];
  if (host && !['127.0.0.1', 'localhost', '::1'].includes(host))
    throw new Error('NON_LOOPBACK_DENIED');
  return connect.apply(this, args);
};
""")
        self.env["NODE_OPTIONS"] = f'--require="{guard}"'
        node = self.root / "node"
        shutil.copy2(self.node, node)
        self.command("recorder-exit7", node, "-e", "process.exit(7)", expected_rc=7)
        self.command("recorder-missing", self.root / "missing-program", expected_rc=127)
        self.command("network-negative", node, "-e",
            "require('net').connect({host:'example.invalid',port:443})", expected_rc=1)
        self.assertIn("NON_LOOPBACK_DENIED", (self.root / "network-negative.stderr").read_text())
        stdout, _ = self.command("copied-node-version", node, "--version")
        self.node_version = stdout.strip().removeprefix("v")
        self.npm_version = json.loads((self.npm_root / "package.json").read_text())["version"]
        self.assertEqual(self.npm_version.split(".")[0], "12")
        node_root = self.root / "installs/node" / self.node_version
        (node_root / "bin").mkdir(parents=True)
        shutil.copy2(self.node, node_root / "bin/node")
        (node_root / ".osdk-complete").touch()
        npm_root = self.root / "installs/npm" / self.npm_version
        shutil.copytree(self.npm_root, npm_root)
        for name in ("npm", "npx"):
            launcher = npm_root / "bin" / name
            launcher.unlink(missing_ok=True)
            launcher.symlink_to(f"{name}-cli.js")
        (npm_root / ".osdk-complete").touch()
        (self.root / "config/config.toml").write_text(
            f'[tools]\nnode="{self.node_version}"\nnpm="{self.npm_version}"\n'
        )
        (self.root / "osdk.toml").write_text("")
        (self.root / "package.json").write_text('{"private":true}')
        (self.root / "home/.npmrc").write_text("")
        shims = self.root / "data/shims"
        shims.mkdir()
        for name in ("npm", "node"):
            shutil.copy2(self.shim, shims / name)
        self.env["PATH"] = str(shims) + os.pathsep + os.defpath
        self.command("node-version", "node", "--version", expected=f"v{self.node_version}")
        self.command("npm-version", "npm", "--version", expected=self.npm_version)
        self.archive = self.root / "fixture.tgz"
        self.pack("1.0.0", command="cli.exe")

    def pack(self, version, command="cli", scripts=True):
        manifest = {"name": NAME, "version": version, "bin": {"global-mode-fixture": command}}
        if scripts:
            manifest["scripts"] = {"postinstall": "node postinstall.js"}
        files = {
            "package.json": json.dumps(manifest).encode(),
            command: PLACEHOLDER,
            "postinstall.js": b"require('fs').writeFileSync('postinstall-marker', 'ran');",
        }
        with tarfile.open(self.archive, "w:gz") as archive:
            for name, content in files.items():
                entry = tarfile.TarInfo(f"package/{name}")
                entry.size, entry.mode = len(content), 0o755
                archive.addfile(entry, io.BytesIO(content))

    def tearDown(self):
        # Retain the installed fixture, receipts, versions and command logs.
        # The unchanged copied tool distributions are identified by provenance.
        shutil.rmtree(self.root / "installs")
        shutil.rmtree(self.root / "data/shims")

    def command(self, label, *args, expected=None, expected_rc=0):
        args = list(map(str, args))
        started = time.monotonic()
        timed_out = False
        try:
            process = subprocess.Popen(args, cwd=self.root, env=self.env,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
            try:
                stdout, stderr = process.communicate(timeout=60)
            except subprocess.TimeoutExpired:
                timed_out = True
                os.killpg(process.pid, signal.SIGKILL)
                stdout, stderr = process.communicate()
            rc = process.returncode
        except FileNotFoundError as error:
            stdout, stderr, rc = "", str(error), 127
        (self.root / f"{label}.stdout").write_text(stdout)
        (self.root / f"{label}.stderr").write_text(stderr)
        (self.root / f"{label}.json").write_text(json.dumps({
            "command": args, "cwd": str(self.root), "env": self.env,
            "rc": rc, "actual_timeout": timed_out, "timeout_seconds": 60,
            "elapsed_seconds": time.monotonic() - started,
            "stdout_sha256": hashlib.sha256(stdout.encode()).hexdigest(),
            "stderr_sha256": hashlib.sha256(stderr.encode()).hexdigest(),
        }, indent=2))
        self.assertFalse(timed_out, label)
        self.assertEqual(rc, expected_rc, stderr)
        if expected is not None:
            self.assertEqual(stdout.strip(), expected)
        return stdout, stderr

    def check_install(self, configured_global, flags, global_install):
        (self.root / "home/.npmrc").write_text(
            "global=true\n" if configured_global else ""
        )
        _, stderr = self.command("install", "npm", "install", *flags,
            self.archive, "--no-audit", "--no-fund")
        prefix = self.root / "data/global/npm"
        global_package = prefix / "lib/node_modules" / NAME
        local_package = self.root / "node_modules" / NAME
        installed = global_package if global_install else local_package
        self.assertTrue(installed.is_dir(), installed)
        self.assertFalse((local_package if global_install else global_package).exists())
        self.assertEqual((installed / "cli.exe").read_bytes(), PLACEHOLDER)
        self.assertFalse((installed / "postinstall-marker").exists())
        sources = prefix / ".osdk-script-sources.json"
        state = self.root / "data/global/.script-diagnostics.toml"
        if global_install:
            self.assertIn(f"osdk: global package {NAME}", stderr)
            self.assertIn("postinstall", stderr)
            self.assertIn("shell", stderr)
            self.assertIn(str(installed / "cli.exe"), stderr)
            record = json.loads(sources.read_text())["entries"][NAME]
            self.assertEqual(record["resolved"], f"file:{self.archive}")
            self.assertTrue(record["binding"])
            self.assertIn(NAME, state.read_text())
        else:
            self.assertNotIn("osdk:", stderr)
            self.assertFalse(sources.exists())
            self.assertFalse(state.exists())
        (self.root / "result.json").write_text(json.dumps({
            "node": self.node_version, "npm": self.npm_version,
            "installed": str(installed), "global": global_install,
            "bin_sha256": hashlib.sha256((installed / "cli.exe").read_bytes()).hexdigest(),
            "source_record": sources.exists(), "diagnostic_record": state.exists(),
        }, indent=2))

    def test_update_and_reinstall(self):
        prefix = self.root / "data/global/npm"
        installed = prefix / "lib/node_modules" / NAME
        state = self.root / "data/global/.script-diagnostics.toml"
        # npm stamps extracted files with the current time. Freeze the fixture
        # timestamp at npm exit, before the shim examines the installed files.
        self.env["FIXTURE_BIN"] = str(installed / "cli")
        with (self.root / "loopback-only.cjs").open("a") as guard:
            guard.write("""
process.on('exit', () => {
  const fs = require('fs');
  const file = process.env.FIXTURE_BIN;
  if (fs.existsSync(file)) fs.utimesSync(file, 1000000000, 1000000000);
});
""")
        previous = None
        for label, version, warn, built in [
            ("add", "1.0.0", True, False),
            ("update", "2.0.0", True, False),
            ("repeat", "2.0.0", False, False),
            ("approve", "2.0.0", False, True),
        ]:
            if warn:
                self.archive = self.root / f"{version}.tgz"
                self.pack(version)
            if built:
                (self.root / "home/.npmrc").write_text(f"allow-scripts=file:{self.archive}\n")
            _, stderr = self.command(label, "npm", "install", "-g", self.archive,
                                     "--no-audit", "--no-fund")
            self.assertEqual(f"osdk: global package {NAME}@" in stderr, warn, stderr)
            self.assertEqual(json.loads((installed / "package.json").read_text())["version"], version)
            self.assertEqual((installed / "postinstall-marker").exists(), built)
            self.assertEqual((installed / "cli").read_bytes(), PLACEHOLDER)
            self.assertEqual((prefix / "bin/global-mode-fixture").resolve(), installed / "cli")
            record = json.loads((prefix / ".osdk-script-sources.json").read_text())["entries"][NAME]
            self.assertEqual(record["resolved"], f"file:{self.archive}")
            self.assertTrue(record["binding"])
            current = state.read_text()
            self.assertEqual(NAME in current, not built)
            if label == "update":
                self.assertNotEqual(current, previous)
                self.assertEqual((installed / "cli").stat().st_mtime_ns, mtime)
            if label == "repeat":
                self.assertEqual(current, previous)
            previous = current
            mtime = (installed / "cli").stat().st_mtime_ns

    def test_ignore_scripts(self):
        self.pack("1.0.0")
        (self.root / "home/.npmrc").write_text(f"allow-scripts=file:{self.archive}\n")
        _, stderr = self.command("ignored", "npm", "install", "-g", self.archive,
                                 "--ignore-scripts", "--no-audit", "--no-fund")
        self.assertIn(f"osdk: global package {NAME}@", stderr)
        self.assertIn("ignore-scripts", stderr)
        package = self.root / "data/global/npm/lib/node_modules" / NAME
        self.assertEqual((package / "cli").read_bytes(), PLACEHOLDER)
        self.assertFalse((package / "postinstall-marker").exists())

    def test_no_lifecycle(self):
        self.pack("1.0.0", scripts=False)
        _, stderr = self.command("plain", "npm", "install", "-g", self.archive,
                                 "--no-audit", "--no-fund")
        self.assertNotIn(f"osdk: global package {NAME}@", stderr)
        package = self.root / "data/global/npm/lib/node_modules" / NAME
        self.assertEqual((package / "cli").read_bytes(), PLACEHOLDER)
        self.assertFalse((package / "postinstall-marker").exists())

    def check_pnpm(self, approved, name_only=False):
        if self.pnpm_root is None:
            self.skipTest("requires --pnpm-root")
        self.pack("1.0.0")
        version = json.loads((self.pnpm_root / "package.json").read_text())["version"]
        self.assertEqual(version.split(".")[0], "11")
        root = self.root / "installs/pnpm" / version
        shutil.copytree(self.pnpm_root, root)
        launcher = root / "bin/pnpm"
        launcher.unlink(missing_ok=True)
        launcher.symlink_to("pnpm.mjs")
        (root / ".osdk-complete").touch()
        with (self.root / "config/config.toml").open("a") as config:
            config.write(f'pnpm="{version}"\n')
        shutil.copy2(self.shim, self.root / "data/shims/pnpm")
        self.command("pnpm-version", "pnpm", "--version", expected=version)
        home = self.root / "data/global/pnpm"
        workspace = home / "global/v11"
        workspace.mkdir(parents=True, exist_ok=True)
        dep_path = f"{NAME}@file:{os.path.relpath(self.archive, workspace / 'group')}"
        key = NAME if name_only else dep_path
        (workspace / "pnpm-workspace.yaml").write_text(
            f"allowBuilds:\n  {key}: {str(approved or name_only).lower()}\n")
        _, stderr = self.command("pnpm-install", "pnpm", "add", "-g", self.archive, "--offline")
        self.assertEqual(f"osdk: global package {NAME}@" in stderr, not approved, stderr)
        if not approved:
            self.assertIn(f"--allow-build={dep_path}", stderr)
        packages = {p.resolve() for p in workspace.rglob(NAME) if (p / "package.json").is_file()}
        self.assertEqual(len(packages), 1)
        package = packages.pop()
        self.assertEqual((package / "cli").read_bytes(), PLACEHOLDER)
        self.assertTrue((home / "bin/global-mode-fixture").is_file())
        self.assertEqual((package / "postinstall-marker").exists(), approved)
        state = self.root / "data/global/.script-diagnostics.toml"
        self.assertEqual(state.exists() and NAME in state.read_text(), not approved)

    def test_pnpm_allowed(self):
        self.check_pnpm(True)

    def test_pnpm_name_alone_does_not_allow_a_file(self):
        self.check_pnpm(False, name_only=True)

    def test_pnpm_denied(self):
        self.check_pnpm(False)

    def test_explicit_global(self):
        self.check_install(False, ["-g"], True)

    def test_config_global(self):
        self.check_install(True, [], True)

    def test_no_global_overrides_config(self):
        self.check_install(True, ["--no-global"], False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("shim", "node", "npm-root", "work-dir"):
        parser.add_argument(f"--{option}", type=Path, required=True)
    parser.add_argument("--pnpm-root", type=Path)
    parser.add_argument("--case", choices=[
        name[5:].replace("_", "-") for name in unittest.defaultTestLoader.getTestCaseNames(GlobalMode)
    ])
    args = parser.parse_args()
    GlobalMode.shim, GlobalMode.node, GlobalMode.npm_root, GlobalMode.work = (
        path.resolve() for path in (args.shim, args.node, args.npm_root, args.work_dir))
    GlobalMode.pnpm_root = args.pnpm_root.resolve() if args.pnpm_root else None
    if not args.pnpm_root and args.case and args.case.startswith("pnpm-"):
        parser.error("pnpm checks require --pnpm-root")
    if GlobalMode.work.exists():
        parser.error("--work-dir must be new")
    GlobalMode.work.mkdir(parents=True)
    (GlobalMode.work / "provenance.json").write_text(json.dumps({
        "shim_sha256": hashlib.sha256(GlobalMode.shim.read_bytes()).hexdigest(),
        "node_sha256": hashlib.sha256(GlobalMode.node.read_bytes()).hexdigest(),
        "npm_manifest_sha256": hashlib.sha256((GlobalMode.npm_root / "package.json").read_bytes()).hexdigest(),
        "pnpm_manifest_sha256": hashlib.sha256(
            (GlobalMode.pnpm_root / "package.json").read_bytes()
        ).hexdigest() if GlobalMode.pnpm_root else None,
    }, indent=2))
    selected = [f"GlobalMode.test_{args.case.replace('-', '_')}"] if args.case else []
    unittest.main(argv=[__file__, *selected], verbosity=2)
