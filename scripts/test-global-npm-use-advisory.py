#!/usr/bin/env python3
"""Linux use/upgrade entrypoints, loopback packages, and copied Node/npm installs.

Run with --osdk, --shim, --node-root, --npm-root, and a new --work-dir. No SDK state
is inherited; command output, return codes, timeouts and artifacts are retained.
"""

import argparse
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tarfile
import threading
import unittest


NAME = "osdk-advisory-fixture"
BIN = "advisory-fixture"


class Registry(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        server = self.server
        if self.path == "/-/ping":
            body, kind = b"{}", "application/json"
        elif self.path == f"/{NAME}":
            versions = {}
            for version, (manifest, archive) in server.packages.items():
                versions[version] = manifest | {"dist": {
                    "tarball": f"{server.url}/{version}.tgz",
                    "shasum": hashlib.sha1(archive).hexdigest(),
                }}
            body = json.dumps({"name": NAME, "dist-tags": {"latest": server.latest},
                               "versions": versions}).encode()
            kind = "application/json"
        elif self.path.endswith(".tgz") and self.path[1:-4] in server.packages:
            _, body = server.packages[self.path[1:-4]]
            kind = "application/octet-stream"
        else:
            server.requests.append([self.path, 404])
            self.send_error(404)
            return
        server.requests.append([self.path, 200])
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def package(version, mode="normal"):
    script = "node postinstall.js"
    manifest = {"name": NAME, "version": version, "bin": {BIN: "cli.exe"},
                "scripts": {"postinstall": script}}
    postinstall = """
const fs = require('fs');
fs.writeFileSync('built.json', JSON.stringify({
  argv: process.argv,
  env: Object.fromEntries(['HOME', 'npm_config_userconfig', 'npm_config_globalconfig',
    'npm_config_prefix', 'npm_config_registry'].map(k => [k, process.env[k]]))
}));
fs.writeFileSync('cli.exe', Buffer.from('MZ-fixture-built'));
"""
    files = {"package.json": json.dumps(manifest).encode(),
             "cli.exe": b"#!/bin/sh\necho placeholder\n"}
    if mode == "missing":
        del files["cli.exe"]
    elif mode == "failure":
        postinstall = "console.error('INSTALL-FAILURE-37'); process.exit(37);"
    elif mode == "unreadable":
        postinstall = "require('fs').writeFileSync('package.json', '{broken');"
    elif mode == "shell":
        postinstall = "require('fs').writeFileSync('built.json', '{}');"
    elif mode == "interrupted":
        # Kill only this lifecycle's verified npm ancestor. Unlike a script
        # error, this leaves the real npm install's readable package in place.
        postinstall = """
const fs = require('fs');
const managerProcess = pid =>
  fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').startsWith(`npm install ${process.env.npm_package_name}@`)
  && fs.realpathSync(`/proc/${pid}/exe`) === fs.realpathSync(process.execPath)
  && fs.realpathSync(`/proc/${pid}/cwd`) === fs.realpathSync(process.env.npm_config_prefix);
let manager = process.ppid;
if (!managerProcess(manager)) {
  manager = Number(fs.readFileSync(`/proc/${manager}/status`, 'utf8').split(String.fromCharCode(10))
    .find(line => line.startsWith('PPid:')).split(':')[1].trim());
}
if (!managerProcess(manager)) throw Error('unexpected npm ancestor');
fs.writeFileSync(process.env.npm_config_cache + '/interrupted-manager.json', JSON.stringify({
  pid: manager, signal: 'SIGKILL', command: fs.readFileSync(`/proc/${manager}/cmdline`, 'utf8')
}));
process.kill(manager, 'SIGKILL');
"""
    files["postinstall.js"] = postinstall.encode()
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name, content in files.items():
            entry = tarfile.TarInfo(f"package/{name}")
            entry.size, entry.mode = len(content), 0o755
            archive.addfile(entry, io.BytesIO(content))
    return manifest, buffer.getvalue()


class Advisory(unittest.TestCase):
    def setUp(self):
        self.root = self.work / self._testMethodName
        self.root.mkdir(parents=True)
        # Stop discovery at this empty fixture project, before the checkout.
        (self.root / "osdk.toml").write_text("")
        self.env = {"PATH": os.defpath, "LC_ALL": "C.UTF-8"}
        for key, dirname in {
            "HOME": "home", "OSDK_CONFIG_DIR": "config", "OSDK_DATA_DIR": "data",
            "OSDK_CACHE_DIR": "cache", "OSDK_STORE_DIR": "store",
            "OSDK_INSTALL_DIR": "installs", "CARGO_HOME": "cargo",
            "RUSTUP_HOME": "rustup", "TMPDIR": "tmp",
        }.items():
            path = self.root / dirname
            path.mkdir()
            self.env[key] = str(path)
        self.node_version = self.node_root.name
        self.npm_version = json.loads((self.npm_root / "package.json").read_text())["version"]
        shutil.copytree(self.node_root, self.root / "installs/node" / self.node_version,
                        symlinks=True)
        shutil.copytree(self.npm_root, self.root / "installs/npm" / self.npm_version,
                        symlinks=True)
        # osdk-generated shell launchers can embed the original install root.
        # Use relative links to the unchanged, copied upstream JS entrypoints.
        manager_bin = self.root / "installs/npm" / self.npm_version / "bin"
        for name in ("npm", "npx"):
            (manager_bin / name).unlink()
            (manager_bin / name).symlink_to(f"{name}-cli.js")
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Registry)
        self.server.url = f"http://127.0.0.1:{self.server.server_port}"
        self.server.packages = {"1.0.0": package("1.0.0")}
        self.server.latest = "1.0.0"
        self.server.requests = []
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        config = f"""
[tools]
node = "{self.node_version}"
npm = "{self.npm_version}"
[sources]
selection = "ordered"
[sources."npm:{NAME}"]
pin = "fixture"
disable = ["npmmirror", "npm"]
[[sources."npm:{NAME}".custom]]
id = "fixture"
kind = "custom"
index_url = "{self.server.url}"
download_url = "{self.server.url}"
[registries.npm]
default = "{self.server.url}"
[settings.precedence]
npm = "osdk"
"""
        self.initial_config = config
        (self.root / "config/config.toml").write_text(config)
        node = self.command("node-version", self.root / "installs/node" / self.node_version / "bin/node",
                            "--version")
        self.assertEqual(node.returncode, 0, node.stderr)
        self.assertEqual(node.stdout.strip(), f"v{self.node_version}")
        npm_env = self.env | {"PATH": str(self.root / "installs/node" / self.node_version / "bin")
                             + os.pathsep + os.defpath}
        result = self.command("npm-version", self.root / "installs/npm" / self.npm_version / "bin/npm",
                          "--version", env=npm_env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), self.npm_version)

    def tearDown(self):
        self.server.shutdown()
        self.thread.join()
        self.server.server_close()
        (self.root / "requests.json").write_text(json.dumps(self.server.requests, indent=2))
        files = self.root / "installs/npm-global"
        inventory = {str(p.relative_to(files)): hashlib.sha256(p.read_bytes()).hexdigest()
                     for p in files.rglob("*") if p.is_file()} if files.exists() else {}
        (self.root / "inventory.json").write_text(json.dumps(inventory, indent=2))

    def command(self, label, *command, env=None):
        prefix = self.root / label
        command = list(map(str, command))
        process = subprocess.Popen(command, cwd=self.root, env=env or self.env,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   text=True, start_new_session=True)
        timeout = False
        try:
            stdout, stderr = process.communicate(timeout=60)
        except subprocess.TimeoutExpired:
            timeout = True
            os.killpg(process.pid, signal.SIGKILL)
            stdout, stderr = process.communicate()
        prefix.with_suffix(".stdout").write_text(stdout)
        prefix.with_suffix(".stderr").write_text(stderr)
        prefix.with_suffix(".json").write_text(json.dumps({
            "command": command, "cwd": str(self.root), "env": env or self.env,
            "rc": process.returncode, "timeout": timeout,
        }, indent=2))
        self.assertFalse(timeout, f"{label} timed out")
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)

    def cli(self, label, *args):
        return self.command(label, self.osdk, "--lang", "en", "--yes", *args)

    def use(self, *options):
        return self.cli("use", "use", "-g", f"npm:{NAME}@latest", "-o", "installer=npm", *options)

    def installed_package(self):
        roots = list((self.root / "installs/npm-global").rglob(f"node_modules/{NAME}"))
        self.assertEqual(len(roots), 1)
        return roots[0]

    def manager_log(self):
        logs = list((self.root / "cache/pkg/npm/_logs").glob("*.log"))
        self.assertTrue(logs, "the real npm command must leave an execution log")
        text = "\n".join(path.read_text() for path in logs)
        self.assertIn(f"info using npm@{self.npm_version}", text)
        self.assertIn(f"info using node@v{self.node_version}", text)
        self.assertNotIn(str(self.npm_root), text)
        self.assertNotIn(str(self.npm_root.resolve()), text)
        return text

    def assert_advisory(self, result):
        self.assertIn(f"{NAME}@", result.stderr)
        self.assertIn("postinstall", result.stderr)
        self.assertIn("allow_builds=true", result.stderr)
        self.assertNotIn("npm config set", result.stderr)

    def test_default_deny(self):
        result = self.use()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_advisory(result)
        root = self.installed_package()
        self.assertFalse((root / "built.json").exists())
        self.assertIn(str(root / "cli.exe"), result.stderr)
        self.assertNotIn(".osdk-stage-", result.stderr)
        self.assertTrue((self.root / "data/shims" / BIN).exists())
        self.assertIn("#!/bin/sh", (root / "cli.exe").read_text())
        self.assertIn('"--ignore-scripts"', self.manager_log())
        state = (self.root / "data/global/.script-diagnostics.toml").read_text()
        self.assertNotIn(".osdk-stage-", state)
        self.assertNotIn("npm_config", state)
        again = self.cli("reuse", "use", "-g", f"npm:{NAME}@latest", "-o", "installer=npm")
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertNotIn("postinstall", again.stderr)

    def test_allow_all(self):
        result = self.use("-o", "allow_builds=true")
        self.assertEqual(result.returncode, 0, result.stderr)
        root = self.installed_package()
        self.assertEqual((root / "cli.exe").read_bytes(), b"MZ-fixture-built")
        built = json.loads((root / "built.json").read_text())
        self.assertIn("native-config/home", built["env"]["HOME"])
        self.assertEqual(built["env"]["npm_config_registry"].rstrip("/"), self.server.url)
        self.assertNotIn("postinstall", result.stderr)
        self.assertNotIn('"--ignore-scripts"', self.manager_log())

    def test_allowed_artifact_advisory(self):
        self.server.packages["1.0.0"] = package("1.0.0", "shell")
        result = self.use("-o", "allow_builds=true")
        self.assertEqual(result.returncode, 0, result.stderr)
        root = self.installed_package()
        self.assertTrue((root / "built.json").is_file())
        self.assertIn(str(root / "cli.exe"), result.stderr)
        self.assertIn("shell", result.stderr)
        self.assertNotIn("blocked", result.stderr)
        self.assertNotIn(".osdk-stage-", result.stderr)

    def test_validation_failure(self):
        self.server.packages["1.0.0"] = package("1.0.0", "missing")
        result = self.use()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assert_advisory(result)
        self.assertIn("missing", result.stderr)
        self.assertEqual(list((self.root / "installs/npm-global").rglob("package.json")), [])
        self.assertEqual(self.initial_config, (self.root / "config/config.toml").read_text())
        self.assertFalse((self.root / "data/global/.script-diagnostics.toml").exists())

    def test_manager_failure(self):
        self.server.packages["1.0.0"] = package("1.0.0", "failure")
        result = self.use("-o", "allow_builds=true")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("INSTALL-FAILURE-37", result.stderr)
        self.assertIn("failed with", result.stderr)
        self.assertIn("exit status: 37", result.stderr)
        self.assertEqual(list((self.root / "installs/npm-global").rglob("package.json")), [])

    def test_interrupted_manager_readable_artifacts(self):
        self.server.packages["1.0.0"] = package("1.0.0", "interrupted")
        result = self.use("-o", "allow_builds=true")
        self.assertEqual(result.returncode, 1, result.stderr)
        interrupted = json.loads((self.root / "cache/pkg/npm/interrupted-manager.json").read_text())
        self.assertEqual(interrupted["signal"], "SIGKILL")
        self.assertTrue(interrupted["command"].startswith(f"npm install {NAME}@"))
        self.assertIn("SIGKILL", result.stderr)
        self.assertIn("shell", result.stderr)
        self.assertIn(NAME, result.stderr)
        self.assertEqual(list((self.root / "installs/npm-global").rglob("package.json")), [])

    def test_unreadable_metadata(self):
        self.server.packages["1.0.0"] = package("1.0.0", "unreadable")
        result = self.use("-o", "allow_builds=true")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(NAME, result.stderr)
        self.assertIn("invalid package.json", result.stderr)
        self.assertEqual(list((self.root / "installs/npm-global").rglob("package.json")), [])

    def test_upgrade(self):
        first = self.use()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.server.packages["2.0.0"] = package("2.0.0")
        self.server.latest = "2.0.0"
        result = self.cli("upgrade", "upgrade", "-g", f"npm:{NAME}")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_advisory(result)
        self.assertIn(f"{NAME}@2.0.0", result.stderr)
        self.assertNotIn(".osdk-stage-", result.stderr)
        self.assertIn('version = "2.0.0"', (self.root / "config/osdk.lock").read_text())

    def test_upgrade_failure_preserves_selection(self):
        first = self.use()
        self.assertEqual(first.returncode, 0, first.stderr)
        paths = [self.root / "config/config.toml", self.root / "config/osdk.lock",
                 self.installed_package() / "package.json"]
        before = {path: path.read_bytes() for path in paths}
        self.server.packages["2.0.0"] = package("2.0.0", "missing")
        self.server.latest = "2.0.0"
        result = self.cli("upgrade-failure", "upgrade", "-g", f"npm:{NAME}")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assert_advisory(result)
        self.assertIn("missing", result.stderr)
        self.assertEqual(before, {path: path.read_bytes() for path in paths})
        self.assertEqual(self.installed_package().parents[3].name, "1.0.0")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("osdk", "shim", "node-root", "npm-root", "work-dir"):
        parser.add_argument(f"--{option}", required=True, type=Path)
    args = parser.parse_args()
    Advisory.osdk, Advisory.node_root, Advisory.npm_root, Advisory.work = (
        path.resolve() for path in (args.osdk, args.node_root, args.npm_root, args.work_dir))
    if Advisory.work.exists():
        parser.error("--work-dir must be new, so each run has clean state")
    Advisory.work.mkdir(parents=True)
    runner = Advisory.work / "runner"
    runner.mkdir()
    shutil.copy2(Advisory.osdk, runner / "osdk")
    shutil.copy2(args.shim.resolve(), runner / "osdk-shim")
    Advisory.osdk = runner / "osdk"
    unittest.main(argv=[__file__], verbosity=2)
