#!/usr/bin/env python3
"""Real Linux npm shim: -g, user npmrc global=true, and --no-global.

Supply a built --shim, a real --node binary, --npm-root (npm 12), and a new
--work-dir. Each case copies the tools and uses fresh SDK, HOME and npm state.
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
        files = {
            "package.json": json.dumps({"name": NAME, "version": "1.0.0",
                "bin": {"global-mode-fixture": "cli.exe"},
                "scripts": {"postinstall": "node postinstall.js"}}).encode(),
            "cli.exe": PLACEHOLDER,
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
    parser.add_argument("--case", choices=["explicit-global", "config-global", "no-global-overrides-config"])
    args = parser.parse_args()
    GlobalMode.shim, GlobalMode.node, GlobalMode.npm_root, GlobalMode.work = (
        path.resolve() for path in (args.shim, args.node, args.npm_root, args.work_dir))
    if GlobalMode.work.exists():
        parser.error("--work-dir must be new")
    GlobalMode.work.mkdir(parents=True)
    (GlobalMode.work / "provenance.json").write_text(json.dumps({
        "shim_sha256": hashlib.sha256(GlobalMode.shim.read_bytes()).hexdigest(),
        "node_sha256": hashlib.sha256(GlobalMode.node.read_bytes()).hexdigest(),
        "npm_manifest_sha256": hashlib.sha256((GlobalMode.npm_root / "package.json").read_bytes()).hexdigest(),
    }, indent=2))
    selected = [f"GlobalMode.test_{args.case.replace('-', '_')}"] if args.case else []
    unittest.main(argv=[__file__, *selected], verbosity=2)
