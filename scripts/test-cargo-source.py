#!/usr/bin/env python3
"""Tests for scripts/cargo-source.py.

The selection step is mocked here on purpose: this suite checks the parsing,
native-configuration detection, config merging and process wiring.  Evidence
that the *real* published osdk picks a source lives in the run notes, not in
this test, so a mocked selection can never be mistaken for a live one.
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import importlib.util
import io
import json
import os
import shutil
import ssl
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
# Importing the helper must not leave a __pycache__ directory in the checkout.
sys.dont_write_bytecode = True


def load_helper():
    spec = importlib.util.spec_from_file_location(
        "cargo_source_helper", HERE / "cargo-source.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


helper = load_helper()

STRICT_WINDOWS_CONFIG_TEST = (
    "OsdkConfigPropagationTests."
    "test_windows_default_configuration_pin_reaches_the_bootstrap_cli"
)


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def real_cargo() -> str | None:
    """A genuine cargo, not the osdk shim that stands in for one on PATH.

    Uses the helper's own finder so these tests also run under `osdk run`,
    where the managed task environment puts the shim first.
    """
    candidate = helper._real_cargo_on_path(os.environ) or shutil.which("cargo")
    if not candidate:
        return None
    try:
        # Run from the repository so a rustup proxy can resolve the pinned
        # toolchain; a real toolchain binary does not care about the cwd.
        completed = subprocess.run(
            [candidate, "--version"],
            cwd=HERE.parent,
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0 or not completed.stdout.startswith("cargo "):
        return None
    return candidate


def real_osdk() -> str | None:
    """A genuine osdk CLI (never the shim), for end-to-end wiring tests."""
    candidate = shutil.which("osdk")
    if not candidate:
        return None
    if Path(candidate).resolve().stem in {"osdk-shim", "osdk-shim.exe"}:
        return None
    try:
        completed = subprocess.run(
            [candidate, "--version"], capture_output=True, text=True, timeout=30
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0 or not completed.stdout.startswith("osdk "):
        return None
    return candidate


class LockParsingTests(unittest.TestCase):
    def test_prefers_anstyle_parse(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "Cargo.lock"
            write(
                lock,
                'version = 4\n'
                '[[package]]\nname = "aaa"\nversion = "0.1.0"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                'checksum = "aa"\n'
                '[[package]]\nname = "anstyle-parse"\nversion = "1.0.0"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                'checksum = "bb"\n',
            )
            self.assertEqual(
                helper.pick_lock_crate(lock), ("anstyle-parse", "1.0.0")
            )

    def test_falls_back_to_first_checksummed_name(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "Cargo.lock"
            write(
                lock,
                'version = 4\n'
                '[[package]]\nname = "zeta"\nversion = "2.0.0"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                'checksum = "cc"\n'
                '[[package]]\nname = "alpha"\nversion = "1.0.0"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                'checksum = "dd"\n',
            )
            self.assertEqual(helper.pick_lock_crate(lock), ("alpha", "1.0.0"))

    def test_rejects_lock_without_checksums(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "Cargo.lock"
            write(lock, 'version = 4\n[[package]]\nname = "x"\nversion = "1.0.0"\n')
            with self.assertRaises(helper.SelectionError):
                helper.pick_lock_crate(lock)

    def test_reads_native_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "osdk.lock"
            write(
                lock,
                'schema = 4\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse"]\n'
                'version = "1.0.0"\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse".native]\n'
                'source = "sparse+https://mirror.example.test/index/"\n',
            )
            self.assertEqual(
                helper.parse_selected_source(lock, "anstyle-parse", "linux-x64"),
                "sparse+https://mirror.example.test/index/",
            )

    def test_rejects_wrong_schema(self):
        # Otherwise-valid content: the only reason to reject this lock is the
        # schema, so the assertion cannot pass because of a later missing field.
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "osdk.lock"
            write(
                lock,
                'schema = 3\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse"]\n'
                'version = "1.0.0"\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse".native]\n'
                'source = "sparse+https://mirror.example.test/index/"\n',
            )
            with self.assertRaises(helper.SelectionError) as raised:
                helper.parse_selected_source(lock, "anstyle-parse", "linux-x64")
            self.assertIn("schema", str(raised.exception))

    def test_rejects_missing_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "osdk.lock"
            write(
                lock,
                'schema = 4\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse"]\n'
                'version = "1.0.0"\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse".native]\n'
                'runtime = "rust"\n',
            )
            with self.assertRaises(helper.SelectionError):
                helper.parse_selected_source(lock, "anstyle-parse", "linux-x64")

    def test_rejects_credentialed_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "osdk.lock"
            write(
                lock,
                'schema = 4\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse"]\n'
                'version = "1.0.0"\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse".native]\n'
                'source = "sparse+https://user:secret@mirror.example.test/index/"\n',
            )
            with self.assertRaises(helper.SelectionError):
                helper.parse_selected_source(lock, "anstyle-parse", "linux-x64")

    def test_rejects_non_https_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            lock = Path(temporary) / "osdk.lock"
            write(
                lock,
                'schema = 4\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse"]\n'
                'version = "1.0.0"\n'
                '[platforms.linux-x64.tools."cargo:anstyle-parse".native]\n'
                'source = "sparse+http://mirror.example.test/index/"\n',
            )
            with self.assertRaises(helper.SelectionError):
                helper.parse_selected_source(lock, "anstyle-parse", "linux-x64")


class NativeDetectionTests(unittest.TestCase):
    def reasons(self, env=None, cwd=None):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) if cwd is None else cwd
            return helper.native_configuration_reasons(
                directory, env if env is not None else {}
            )

    def test_protocol_alone_is_not_a_source(self):
        self.assertEqual(
            self.reasons({"CARGO_REGISTRIES_CRATES_IO_PROTOCOL": "sparse"}), []
        )

    def test_replace_with_environment_is_native(self):
        reasons = self.reasons(
            {"CARGO_SOURCE_CRATES_IO_REPLACE_WITH": "internal"}
        )
        self.assertTrue(reasons)

    def test_registry_token_environment_is_native(self):
        reasons = self.reasons({"CARGO_REGISTRIES_INTERNAL_TOKEN": "secret"})
        self.assertTrue(reasons)

    def test_config_file_source_is_native(self):
        with tempfile.TemporaryDirectory() as temporary:
            cwd = Path(temporary)
            write(
                cwd / ".cargo" / "config.toml",
                '[source.crates-io]\nreplace-with = "internal"\n',
            )
            self.assertTrue(self.reasons({}, cwd))

    def test_generated_block_is_not_native(self):
        with tempfile.TemporaryDirectory() as temporary:
            cwd = Path(temporary)
            write(
                cwd / ".cargo" / "config.toml",
                helper.render_block("sparse+https://mirror.example.test/index/"),
            )
            self.assertEqual(self.reasons({}, cwd), [])

    def test_unrelated_sections_are_not_native(self):
        with tempfile.TemporaryDirectory() as temporary:
            cwd = Path(temporary)
            write(
                cwd / ".cargo" / "config.toml",
                "[net]\ngit-fetch-with-cli = true\n\n"
                "[resolver]\nincompatible-rust-versions = \"fallback\"\n",
            )
            self.assertEqual(self.reasons({}, cwd), [])

    def test_home_config_is_native_when_the_task_redirected_cargo_home(self):
        # A managed task environment sets CARGO_HOME to osdk's home and records
        # that the caller had none. Cargo would then read the managed home, so
        # the helper must look at the caller's default `~/.cargo` instead.
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary) / "home"
            write(
                home / ".cargo" / "config.toml",
                '[source.crates-io]\nreplace-with = "company"\n',
            )
            env = {
                "CARGO_HOME": str(Path(temporary) / "managed"),
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "0",
                "HOME": str(home),
            }
            self.assertTrue(self.reasons(env))

    def test_explicit_cargo_home_hides_the_platform_default(self):
        # Without the task bookkeeping, an explicit CARGO_HOME is the caller's
        # effective home; `~/.cargo` is not read by Cargo and must not be
        # mistaken for a native source (this is the CI `prepare` case).
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary) / "home"
            write(
                home / ".cargo" / "config.toml",
                '[source.crates-io]\nreplace-with = "company"\n',
            )
            env = {
                "CARGO_HOME": str(Path(temporary) / "job-home"),
                "HOME": str(home),
            }
            self.assertEqual(self.reasons(env), [])

    def test_recorded_original_cargo_home_is_native(self):
        with tempfile.TemporaryDirectory() as temporary:
            original = Path(temporary) / "company-cargo"
            write(
                original / "config.toml",
                '[source.crates-io]\nreplace-with = "company"\n',
            )
            env = {
                "CARGO_HOME": str(Path(temporary) / "managed"),
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "1",
                "OSDK_ORIG_CARGO_HOME": str(original),
                "HOME": str(Path(temporary) / "home"),
            }
            self.assertTrue(self.reasons(env))

    def test_recorded_original_credentials_are_native(self):
        with tempfile.TemporaryDirectory() as temporary:
            original = Path(temporary) / "company-cargo"
            write(original / "credentials.toml", "[registries.company]\ntoken = \"x\"\n")
            env = {
                "CARGO_HOME": str(Path(temporary) / "managed"),
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "1",
                "OSDK_ORIG_CARGO_HOME": str(original),
            }
            self.assertTrue(self.reasons(env))


class MergeTests(unittest.TestCase):
    def test_preserves_unrelated_sections_and_is_idempotent(self):
        with tempfile.TemporaryDirectory() as temporary:
            config = Path(temporary) / "config.toml"
            write(
                config,
                "[net]\ngit-fetch-with-cli = true\n\n"
                "[resolver]\nincompatible-rust-versions = \"fallback\"\n",
            )
            index = "sparse+https://mirror.example.test/index/"
            helper.merge_source_block(config, index)
            helper.merge_source_block(config, index)
            text = config.read_text(encoding="utf-8")
            self.assertIn("[net]\ngit-fetch-with-cli = true", text)
            self.assertIn('incompatible-rust-versions = "fallback"', text)
            self.assertEqual(text.count(helper.MARKER_BEGIN), 1)
            self.assertEqual(text.count(index), 1)

    def test_official_index_removes_generated_block(self):
        with tempfile.TemporaryDirectory() as temporary:
            config = Path(temporary) / "config.toml"
            write(config, "[net]\ngit-fetch-with-cli = true\n")
            helper.merge_source_block(
                config, "sparse+https://mirror.example.test/index/"
            )
            helper.merge_source_block(config, helper.OFFICIAL_INDEX)
            text = config.read_text(encoding="utf-8")
            self.assertNotIn(helper.MARKER_BEGIN, text)
            self.assertIn("[net]", text)


class ProcessWiringTests(unittest.TestCase):
    def setUp(self):
        # A developer's real `~/.cargo/config.toml` sits in the ancestry of the
        # checkout and would be detected as native configuration.  Every wiring
        # test runs from an unrelated temporary directory so only the variables
        # a test sets can influence the decision.
        self._previous_cwd = os.getcwd()
        self._isolated_cwd = tempfile.TemporaryDirectory()
        os.chdir(self._isolated_cwd.name)

    def tearDown(self):
        os.chdir(self._previous_cwd)
        self._isolated_cwd.cleanup()

    def namespace(self, **overrides):
        values = {
            "osdk": "osdk",
            "project_root": HERE.parent,
            "timeout": 1.0,
            "cargo": "/fake/cargo",
            "rust_toolchain": "",
            "command": ["build", "--workspace"],
            "cargo_home": [],
        }
        values.update(overrides)
        return argparse.Namespace(**values)

    def test_run_inserts_config_before_builtin_subcommand(self):
        completed = mock.Mock(returncode=42)
        with tempfile.TemporaryDirectory() as temporary:
            env = {
                "CARGO_HOME": str(Path(temporary) / "cargo"),
                "PATH": os.environ.get("PATH", ""),
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", return_value=("anstyle-parse", "1.0.0", "sparse+https://mirror.example.test/index/")
            ), mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ) as run:
                code = helper.command_run(self.namespace())
            self.assertEqual(code, 42)
            command = run.call_args.args[0]
            self.assertEqual(command[0], "/fake/cargo")
            self.assertEqual(command[1], "--config")
            self.assertEqual(command[3:], ["build", "--workspace"])
            self.assertIsNone(run.call_args.kwargs["stdin"])
            self.assertIn("OSDK_CARGO_SOURCE_CONFIG", run.call_args.kwargs["env"])

    def test_run_inserts_config_after_external_subcommand(self):
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            env = {"PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", return_value=("anstyle-parse", "1.0.0", "sparse+https://mirror.example.test/index/")
            ), mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ) as run:
                helper.command_run(self.namespace(command=["clippy", "--workspace"]))
            command = run.call_args.args[0]
            self.assertEqual(command[0:3], ["/fake/cargo", "clippy", "--config"])
            self.assertEqual(command[4:], ["--workspace"])

    def test_run_plain_command_exports_config_without_injecting(self):
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            env = {"PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", return_value=("anstyle-parse", "1.0.0", "sparse+https://mirror.example.test/index/")
            ), mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ) as run:
                code = helper.command_run(
                    self.namespace(cargo="", command=["python", "scripts/test-workspace.py"])
                )
            self.assertEqual(code, 0)
            self.assertEqual(
                run.call_args.args[0], ["python", "scripts/test-workspace.py"]
            )
            self.assertIn("OSDK_CARGO_SOURCE_CONFIG", run.call_args.kwargs["env"])

    def test_run_plain_command_failure_does_not_start(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = {"PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                side_effect=helper.SelectionError("all sources failed"),
            ), mock.patch.object(helper.subprocess, "run") as run:
                code = helper.command_run(
                    self.namespace(cargo="", command=["python", "scripts/test-workspace.py"])
                )
            self.assertNotEqual(code, 0)
            run.assert_not_called()

    def test_native_configuration_runs_without_injection(self):
        completed = mock.Mock(returncode=0)
        with mock.patch.dict(
            os.environ,
            {"CARGO_SOURCE_CRATES_IO_REPLACE_WITH": "internal"},
            clear=True,
        ), mock.patch.object(
            helper, "select_source", side_effect=AssertionError("must not select")
        ), mock.patch.object(
            helper.subprocess, "run", return_value=completed
        ) as run:
            code = helper.command_run(self.namespace())
        self.assertEqual(code, 0)
        self.assertEqual(run.call_args.args[0], ["/fake/cargo", "build", "--workspace"])

    def test_native_original_cargo_home_is_restored_for_the_child(self):
        # A managed task environment points CARGO_HOME at osdk's home. The
        # caller's explicit original must be what the child Cargo reads, not the
        # managed home, and no public source may be injected.
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            original = Path(temporary) / "company-cargo"
            write(
                original / "config.toml",
                '[source.crates-io]\nreplace-with = "company"\n',
            )
            env = {
                "CARGO_HOME": str(Path(temporary) / "managed"),
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "1",
                "OSDK_ORIG_CARGO_HOME": str(original),
                "PATH": os.environ.get("PATH", ""),
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ), mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ) as run:
                code = helper.command_run(self.namespace())
        self.assertEqual(code, 0)
        child = run.call_args.kwargs["env"]
        self.assertEqual(child["CARGO_HOME"], str(original))
        self.assertNotIn("OSDK_CARGO_SOURCE_CONFIG", child)
        self.assertEqual(run.call_args.args[0], ["/fake/cargo", "build", "--workspace"])

    def test_unset_original_cargo_home_is_removed_for_the_child(self):
        # The caller had no CARGO_HOME, so Cargo used the platform default. The
        # child must see the same thing, not osdk's managed home.
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary) / "home"
            write(
                home / ".cargo" / "config.toml",
                '[source.crates-io]\nreplace-with = "company"\n',
            )
            env = {
                "CARGO_HOME": str(Path(temporary) / "managed"),
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "0",
                "HOME": str(home),
                "PATH": os.environ.get("PATH", ""),
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ), mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ) as run:
                code = helper.command_run(self.namespace())
        self.assertEqual(code, 0)
        child = run.call_args.kwargs["env"]
        self.assertNotIn("CARGO_HOME", child)
        self.assertNotIn("OSDK_CARGO_SOURCE_CONFIG", child)

    def test_real_cargo_lookup_skips_the_osdk_shim(self):
        # Unix shims are symlinks to `osdk-shim`; the finder must not stop at
        # the first `cargo` on PATH. The shim is the red control: choosing it
        # would rewrite CARGO_HOME and hide the native configuration.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shims = root / "shims"
            real = root / "toolchain" / "bin"
            shims.mkdir()
            real.mkdir(parents=True)
            launcher = shims / "osdk-shim"
            launcher.write_text("", encoding="utf-8")
            try:
                os.symlink(launcher, shims / "cargo")
            except (OSError, NotImplementedError):
                self.skipTest("cannot create a shim symlink on this platform")
            real_cargo = real / "cargo"
            real_cargo.write_text("", encoding="utf-8")
            env = {"PATH": os.pathsep.join([str(shims), str(real)])}
            found = helper._real_cargo_on_path(env)
        self.assertEqual(found, str(real_cargo))
        self.assertNotEqual(found, str(shims / "cargo"))

    def test_windows_lookup_uses_cargo_exe_not_the_extensionless_shim(self):
        # Windows shims are extension-less copies next to a `.cmd` wrapper; a
        # real Cargo is `cargo.exe`. Looking for the `.exe` skips the copy.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "cargo").write_text("shim copy", encoding="utf-8")
            real = root / "cargo.exe"
            real.write_text("real", encoding="utf-8")
            found = helper._real_cargo_on_path({"PATH": str(root)}, windows=True)
        self.assertEqual(found, str(real))

    def test_rust_toolchain_puts_its_cargo_and_rustc_ahead_of_wrong_path(self):
        # `rustup run TOOLCHAIN python ...` only selects the Python process. It
        # does not make a later Cargo subprocess use TOOLCHAIN, and a genuine
        # Cargo already ahead on PATH can therefore make an MSRV gate test the
        # repository's current compiler. Resolve the requested Cargo itself and
        # put its sibling rustc first as well.
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            wrong = root / "wrong" / "bin"
            selected = root / "1.91.1" / "bin"
            wrong.mkdir(parents=True)
            selected.mkdir(parents=True)
            suffix = ".exe" if os.name == "nt" else ""
            for directory in (wrong, selected):
                for program in ("cargo", "rustc"):
                    path = directory / f"{program}{suffix}"
                    path.write_text("", encoding="utf-8")
                    path.chmod(path.stat().st_mode | stat.S_IXUSR)
            selected_cargo = selected / f"cargo{suffix}"
            resolved = subprocess.CompletedProcess(
                ["rustup", "which"],
                0,
                stdout=f"{selected_cargo}\n",
                stderr="",
            )
            env = {
                "PATH": os.pathsep.join([str(wrong), str(selected)]),
                "RUSTUP_TOOLCHAIN": "1.98.0",
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", helper.OFFICIAL_INDEX),
            ), mock.patch.object(
                helper.subprocess, "run", side_effect=[resolved, completed]
            ) as run:
                code = helper.command_run(
                    self.namespace(cargo="", rust_toolchain="1.91.1")
                )
            child_path = run.call_args_list[1].kwargs["env"]["PATH"].split(
                os.pathsep
            )
            selected_rustc_exists = (
                Path(child_path[0]) / f"rustc{suffix}"
            ).is_file()
        self.assertEqual(code, 0)
        self.assertEqual(
            run.call_args_list[0].args[0],
            ["rustup", "which", "--toolchain", "1.91.1", "cargo"],
        )
        self.assertEqual(
            run.call_args_list[1].args[0],
            [str(selected_cargo), "build", "--workspace"],
        )
        self.assertEqual(child_path[0], str(selected))
        self.assertTrue(selected_rustc_exists)
        self.assertNotEqual(child_path[0], str(wrong))

    def test_rust_toolchain_resolution_failure_does_not_start_cargo(self):
        failed = subprocess.CompletedProcess(
            ["rustup", "which"],
            1,
            stdout="",
            stderr="toolchain is not installed",
        )
        env = {"PATH": os.environ.get("PATH", "")}
        with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
            helper,
            "select_source",
            side_effect=AssertionError("must not select a source"),
        ), mock.patch.object(helper.subprocess, "run", return_value=failed) as run:
            code = helper.command_run(
                self.namespace(cargo="", rust_toolchain="1.91.1")
            )
        self.assertEqual(code, 1)
        run.assert_called_once()
        self.assertEqual(
            run.call_args.args[0],
            ["rustup", "which", "--toolchain", "1.91.1", "cargo"],
        )

    def test_native_direct_cargo_uses_the_toolchain_binary(self):
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shims = root / "shims"
            real = root / "toolchain" / "bin"
            shims.mkdir()
            real.mkdir(parents=True)
            launcher = shims / "osdk-shim"
            launcher.write_text("", encoding="utf-8")
            try:
                os.symlink(launcher, shims / "cargo")
            except (OSError, NotImplementedError):
                self.skipTest("cannot create a shim symlink on this platform")
            real_cargo = real / "cargo"
            real_cargo.write_text("", encoding="utf-8")
            env = {
                "PATH": os.pathsep.join([str(shims), str(real), "/usr/bin", "/bin"]),
                "CARGO_SOURCE_CRATES_IO_REPLACE_WITH": "internal",
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ), mock.patch.object(helper.subprocess, "run", return_value=completed) as run:
                code = helper.command_run(
                    self.namespace(cargo="", command=["build", "--workspace"])
                )
        self.assertEqual(code, 0)
        self.assertEqual(run.call_args.args[0], [str(real_cargo), "build", "--workspace"])
        child_path = run.call_args.kwargs["env"]["PATH"].split(os.pathsep)
        self.assertEqual(child_path[0], str(real))

    def test_native_script_puts_the_real_cargo_bin_first(self):
        # A plain script starts its own Cargo. Putting the toolchain bin first
        # means that nested Cargo also skips the shim, not just the direct one.
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shims = root / "shims"
            real = root / "toolchain" / "bin"
            shims.mkdir()
            real.mkdir(parents=True)
            launcher = shims / "osdk-shim"
            launcher.write_text("", encoding="utf-8")
            try:
                os.symlink(launcher, shims / "cargo")
            except (OSError, NotImplementedError):
                self.skipTest("cannot create a shim symlink on this platform")
            (real / "cargo").write_text("", encoding="utf-8")
            env = {
                "PATH": os.pathsep.join([str(shims), str(real), "/usr/bin", "/bin"]),
                "CARGO_SOURCE_CRATES_IO_REPLACE_WITH": "internal",
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ), mock.patch.object(helper.subprocess, "run", return_value=completed) as run:
                code = helper.command_run(
                    self.namespace(cargo="", command=["python", "scripts/test-workspace.py"])
                )
        self.assertEqual(code, 0)
        self.assertEqual(
            run.call_args.args[0], ["python", "scripts/test-workspace.py"]
        )
        child_path = run.call_args.kwargs["env"]["PATH"].split(os.pathsep)
        self.assertEqual(child_path[0], str(real))

    def test_real_cargo_reads_the_restored_home(self):
        cargo = real_cargo()
        if cargo is None:
            self.skipTest("no genuine cargo on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary) / "home"
            write(
                home / ".cargo" / "config.toml",
                '[source.crates-io]\nreplace-with = "company"\n\n'
                '[source.company]\n'
                'registry = "sparse+https://company.example.test/index/"\n',
            )
            env = {
                "CARGO_HOME": str(Path(temporary) / "managed"),
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "0",
                "HOME": str(home),
            }
            base = {
                key: value
                for key, value in os.environ.items()
                if not key.startswith("CARGO_")
                and not key.startswith("OSDK_ORIG_CARGO_HOME")
            }
            child = helper._restore_caller_cargo_home({**base, **env})
            self.assertNotIn("CARGO_HOME", child)
            # Only CARGO_HOME is under test; keep the toolchain where the real
            # cargo found it so the rustup proxy does not try to download one
            # into the temporary HOME.
            child["RUSTUP_HOME"] = os.environ.get(
                "RUSTUP_HOME", str(Path.home() / ".rustup")
            )
            completed = subprocess.run(
                [cargo, "-Zunstable-options", "config", "get", "--show-origin", "source"],
                env={**child, "RUSTC_BOOTSTRAP": "1"},
                cwd=HERE.parent,
                capture_output=True,
                text=True,
                timeout=60,
            )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("company.example.test", completed.stdout)
        # `--show-origin` names the file each value came from; it must be the
        # caller's config, not the managed directory or an ancestor.
        self.assertIn(str(home / ".cargo" / "config.toml"), completed.stdout)

    def test_official_index_runs_without_injection(self):
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            env = {"PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", helper.OFFICIAL_INDEX),
            ), mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ) as run:
                helper.command_run(self.namespace())
            self.assertEqual(run.call_args.args[0], ["/fake/cargo", "build", "--workspace"])

    def test_selection_failure_does_not_start_cargo(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = {"PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                side_effect=helper.SelectionError("all sources failed"),
            ), mock.patch.object(helper.subprocess, "run") as run:
                code = helper.command_run(self.namespace())
            self.assertNotEqual(code, 0)
            run.assert_not_called()

    def test_prepare_writes_selected_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            with mock.patch.dict(
                os.environ, {"PATH": os.environ.get("PATH", "")}, clear=True
            ), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", "sparse+https://mirror.example.test/index/"),
            ):
                code = helper.command_prepare(
                    self.namespace(cargo_home=[str(cargo_home)])
                )
            self.assertEqual(code, 0)
            text = (cargo_home / "config.toml").read_text(encoding="utf-8")
            self.assertIn('replace-with = "osdk-selected"', text)
            self.assertIn("sparse+https://mirror.example.test/index/", text)

    def test_prepare_keeps_native_configuration(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            with mock.patch.dict(
                os.environ,
                {
                    "CARGO_REGISTRIES_INTERNAL_INDEX": "sparse+https://internal/",
                    "PATH": os.environ.get("PATH", ""),
                },
                clear=True,
            ), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ):
                code = helper.command_prepare(
                    self.namespace(cargo_home=[str(cargo_home)])
                )
            self.assertEqual(code, 0)
            self.assertFalse((cargo_home / "config.toml").exists())

    def test_prepare_fails_closed(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            with mock.patch.dict(
                os.environ, {"PATH": os.environ.get("PATH", "")}, clear=True
            ), mock.patch.object(
                helper,
                "select_source",
                side_effect=helper.SelectionError("all sources failed"),
            ):
                code = helper.command_prepare(
                    self.namespace(cargo_home=[str(cargo_home)])
                )
            self.assertNotEqual(code, 0)
            self.assertFalse((cargo_home / "config.toml").exists())


class OsdkConfigPropagationTests(unittest.TestCase):
    """The three configuration paths a run can take.

    default (no user configuration) -> the helper selects a source;
    a native Cargo source -> kept untouched;
    a source pinned in osdk's own ``[sources]`` -> local runs keep
    ``OSDK_CONFIG_DIR`` so the bootstrap CLI honours the pin, while CI runs
    start from an empty configuration.
    """

    def setUp(self):
        self._previous_cwd = os.getcwd()
        self._isolated_cwd = tempfile.TemporaryDirectory()
        os.chdir(self._isolated_cwd.name)

    def tearDown(self):
        os.chdir(self._previous_cwd)
        self._isolated_cwd.cleanup()

    def test_local_run_keeps_the_user_osdk_configuration(self):
        completed = mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as temporary:
            env = {
                "PATH": os.environ.get("PATH", ""),
                "OSDK_CONFIG_DIR": str(Path(temporary) / "user-config"),
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", "sparse+https://mirror.example.test/index/"),
            ) as select, mock.patch.object(
                helper.subprocess, "run", return_value=completed
            ):
                code = helper.command_run(
                    argparse.Namespace(
                        osdk="osdk",
                        project_root=HERE.parent,
                        timeout=1.0,
                        cargo="/fake/cargo",
                        command=["build"],
                        cargo_home=[],
                    )
                )
        self.assertEqual(code, 0)
        self.assertTrue(select.call_args.kwargs["user_config"])

    def test_prepare_starts_from_an_empty_osdk_configuration(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            env = {
                "PATH": os.environ.get("PATH", ""),
                "OSDK_CONFIG_DIR": str(Path(temporary) / "user-config"),
            }
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", "sparse+https://mirror.example.test/index/"),
            ) as select:
                code = helper.command_prepare(
                    argparse.Namespace(
                        osdk="osdk",
                        project_root=HERE.parent,
                        timeout=1.0,
                        cargo="",
                        command=[],
                        cargo_home=[str(cargo_home)],
                    )
                )
        self.assertEqual(code, 0)
        self.assertFalse(select.call_args.kwargs["user_config"])

    def test_windows_bootstrap_keeps_system_paths_but_isolates_the_profile(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            caller = {
                "SYSTEMROOT": "Z:/Windows",
                "WINDIR": "Z:/Windows",
                "SYSTEMDRIVE": "Z:",
                "USERPROFILE": "Z:/profile",
                "TEMP": "Z:/temp",
                "OSDK_SOURCE_MODE": "env",
            }
            with mock.patch.dict(os.environ, caller, clear=True), mock.patch.object(
                helper.os, "name", "nt"
            ):
                env = helper._bootstrap_env(root, user_config=False)
            for name in ("SYSTEMROOT", "WINDIR", "SYSTEMDRIVE"):
                self.assertEqual(env[name], caller[name])
            self.assertEqual(env["USERPROFILE"], str(root / "home"))
            self.assertEqual(env["TEMP"], str(root / "tmp"))
            self.assertEqual(env["TMP"], str(root / "tmp"))
            self.assertNotIn("OSDK_SOURCE_MODE", env)

    def test_bootstrap_env_only_inherits_osdk_configuration_locally(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            env = {"OSDK_CONFIG_DIR": "/user/osdk/config"}
            with mock.patch.dict(os.environ, env, clear=True):
                local = helper._bootstrap_env(root, user_config=True)
                ci = helper._bootstrap_env(root, user_config=False)
        self.assertEqual(local["OSDK_CONFIG_DIR"], "/user/osdk/config")
        self.assertEqual(ci["OSDK_CONFIG_DIR"], str(root / "osdk" / "config"))

    @unittest.skipIf(
        os.name == "nt",
        "XDG absolute-path semantics are Linux/macOS-only; Windows uses the known-folder cases",
    )
    def test_bootstrap_env_inherits_the_default_xdg_configuration(self):
        # No OSDK_CONFIG_DIR: the caller's CLI still resolves a platform default
        # from XDG_CONFIG_HOME, and a pin saved there must reach the bootstrap.
        # Use host-absolute temporary paths: a POSIX literal such as `/user/xdg`
        # is not absolute to a Windows interpreter, so the expectation must not
        # depend on the host's path flavour here.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            home = root / "home"
            xdg = root / "xdg"
            home.mkdir()
            xdg.mkdir()
            env = {"HOME": str(home), "XDG_CONFIG_HOME": str(xdg)}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper.platform, "system", return_value="Linux"
            ):
                local = helper._bootstrap_env(root / "bootstrap", user_config=True)
        self.assertEqual(Path(local["OSDK_CONFIG_DIR"]), xdg / "osdk")

    def test_bootstrap_env_inherits_the_home_configuration_without_xdg(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            home = root / "home"
            home.mkdir()
            env = {"HOME": str(home)}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper.platform, "system", return_value="Linux"
            ):
                local = helper._bootstrap_env(root / "bootstrap", user_config=True)
        self.assertEqual(Path(local["OSDK_CONFIG_DIR"]), home / ".config" / "osdk")

    def test_bootstrap_env_ignores_a_relative_xdg_configuration(self):
        # The XDG specification only honours an absolute path; `directories`
        # falls back to `$HOME/.config` otherwise.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            home = root / "home"
            home.mkdir()
            env = {"HOME": str(home), "XDG_CONFIG_HOME": "relative/xdg"}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper.platform, "system", return_value="Linux"
            ):
                local = helper._bootstrap_env(root / "bootstrap", user_config=True)
        self.assertEqual(Path(local["OSDK_CONFIG_DIR"]), home / ".config" / "osdk")

    def test_platform_default_configuration_directories(self):
        linux = helper._caller_osdk_config_dir({"HOME": "/home/u"}, system="Linux")
        darwin = helper._caller_osdk_config_dir({"HOME": "/Users/u"}, system="Darwin")
        # Windows resolves the Roaming AppData known folder, not `APPDATA`. Mock
        # the resolver so this stays a pure platform mapping on every host, and
        # pass a different `APPDATA` to assert the known folder wins. The real
        # ctypes call is checked separately by the Windows-host test below.
        with mock.patch.object(
            helper,
            "_windows_roaming_appdata",
            return_value="C:/Users/u/AppData/Roaming",
        ):
            windows = helper._caller_osdk_config_dir(
                {"APPDATA": "C:/rewritten/AppData"}, system="Windows"
            )
        self.assertEqual(Path(linux), Path("/home/u/.config/osdk"))
        self.assertEqual(
            Path(darwin), Path("/Users/u/Library/Application Support/osdk")
        )
        self.assertEqual(
            Path(windows), Path("C:/Users/u/AppData/Roaming") / "osdk" / "config"
        )

    def test_windows_reads_the_known_folder_not_appdata(self):
        # `directories` asks the shell for Roaming AppData, and a managed or
        # activated environment can rewrite `APPDATA`.  Reading the variable
        # would point the bootstrap CLI at a directory the caller's CLI never
        # uses.  Patching the known-folder resolver makes this a red control:
        # reverting to `APPDATA` returns the rewritten path and fails here.
        with mock.patch.object(
            helper,
            "_windows_roaming_appdata",
            return_value="C:/Users/u/AppData/Roaming",
        ):
            resolved = helper._caller_osdk_config_dir(
                {"APPDATA": "C:/rewritten/AppData"}, system="Windows"
            )
        self.assertEqual(
            Path(resolved), Path("C:/Users/u/AppData/Roaming") / "osdk" / "config"
        )

    def test_windows_reads_the_known_folder_without_appdata(self):
        with mock.patch.object(
            helper,
            "_windows_roaming_appdata",
            return_value="C:/Users/u/AppData/Roaming",
        ):
            resolved = helper._caller_osdk_config_dir({}, system="Windows")
        self.assertEqual(
            Path(resolved), Path("C:/Users/u/AppData/Roaming") / "osdk" / "config"
        )

    def test_windows_falls_back_to_appdata_when_the_shell_cannot_answer(self):
        with mock.patch.object(helper, "_windows_roaming_appdata", return_value=None):
            resolved = helper._caller_osdk_config_dir(
                {"APPDATA": "/appdata"}, system="Windows"
            )
        self.assertEqual(Path(resolved), Path("/appdata/osdk/config"))

    @unittest.skipUnless(os.name == "nt", "the known-folder API is Windows-only")
    def test_windows_known_folder_answers_on_a_windows_host(self):
        # The mocked cases above prove the wiring; this one proves the ctypes
        # call itself returns a real Roaming AppData path on Windows.
        resolved = helper._windows_roaming_appdata()
        self.assertTrue(resolved)
        self.assertTrue(Path(resolved).is_absolute())

    def test_unix_home_missing_uses_the_password_database(self):
        # `directories` falls back to the passwd entry when HOME is unset; a
        # tool that clears HOME must not make the pin directory unresolvable.
        try:
            import pwd

            home = pwd.getpwuid(os.getuid()).pw_dir
        except (ImportError, KeyError, OSError):
            self.skipTest("no password database entry for this user")
        if not home:
            self.skipTest("the password database has no home directory")
        for system, suffix in (
            ("Linux", Path(".config") / "osdk"),
            ("Darwin", Path("Library") / "Application Support" / "osdk"),
        ):
            resolved = helper._caller_osdk_config_dir({}, system=system)
            self.assertEqual(Path(resolved), Path(home) / suffix)

    @unittest.skipIf(
        os.name == "nt",
        "Windows resolves the config directory from a known folder, not HOME/XDG",
    )
    def test_default_configuration_pin_reaches_the_bootstrap_cli(self):
        # End-to-end wiring: save a pin and a custom source the way a
        # contributor does, without setting OSDK_CONFIG_DIR, then run the real
        # CLI with the environment the bootstrap would get. The red control is
        # the isolated empty config the old code pointed at, where neither the
        # pin nor the custom source is visible.
        osdk = real_osdk()
        if osdk is None:
            self.skipTest("no genuine osdk CLI on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            home = root / "home"
            xdg = root / "xdg"
            home.mkdir()
            xdg.mkdir()
            # The expected directory is derived from the platform here, not from
            # the helper under test: macOS ignores XDG_CONFIG_HOME and uses
            # `~/Library/Application Support/osdk`, Linux follows XDG. Windows
            # resolves a known folder and is covered by the Windows cases.
            if sys.platform == "darwin":
                expected = home / "Library" / "Application Support" / "osdk"
            else:
                expected = xdg / "osdk"
            caller = {
                "HOME": str(home),
                "XDG_CONFIG_HOME": str(xdg),
                "PATH": os.environ.get("PATH", ""),
                "LANG": os.environ.get("LANG", "C.UTF-8"),
                "LC_ALL": os.environ.get("LC_ALL", "C.UTF-8"),
            }
            pinned = subprocess.run(
                [osdk, "source", "pin", "cargo:anstyle-parse", "crates-io"],
                env=caller,
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(pinned.returncode, 0, pinned.stderr)
            added = subprocess.run(
                [
                    osdk,
                    "source",
                    "add",
                    "cargo:anstyle-parse",
                    "--id",
                    "corp-mirror",
                    "--download-url",
                    "https://mirror.example.test/crates",
                    "--index-url",
                    "sparse+https://mirror.example.test/index/",
                ],
                env=caller,
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(added.returncode, 0, added.stderr)
            self.assertTrue((expected / "config.toml").is_file())
            bootstrap_root = root / "bootstrap"
            for directory in (Path("home"), Path("osdk") / "config"):
                (bootstrap_root / directory).mkdir(parents=True, exist_ok=True)
            with mock.patch.dict(os.environ, caller, clear=True):
                bootstrap = helper._bootstrap_env(bootstrap_root, user_config=True)
            self.assertEqual(Path(bootstrap["OSDK_CONFIG_DIR"]), expected)
            listed = subprocess.run(
                [osdk, "source", "list", "cargo:anstyle-parse"],
                env=bootstrap,
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(listed.returncode, 0, listed.stderr)
            self.assertIn("[pinned]", listed.stdout)
            self.assertIn("corp-mirror", listed.stdout)
            isolated = dict(bootstrap)
            isolated["OSDK_CONFIG_DIR"] = str(bootstrap_root / "osdk" / "config")
            unlisted = subprocess.run(
                [osdk, "source", "list", "cargo:anstyle-parse"],
                env=isolated,
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(unlisted.returncode, 0, unlisted.stderr)
            self.assertNotIn("[pinned]", unlisted.stdout)
            self.assertNotIn("corp-mirror", unlisted.stdout)

    def test_windows_config_write_path_matrix(self):
        # Windows supplies the resolved path, while WINEPREFIX is a Unix host
        # path. Exercise those grammars explicitly rather than asking the host
        # Path implementation to interpret both. The matrix keeps drive case,
        # separator style, containment boundaries and traversal independent.
        prefix = "/tmp/osdk-cargo-source-wine-prefix"
        env = {"WINEPREFIX": prefix}
        prefix_backslash = prefix.replace("/", "\\")
        allowed = (
            r"C:\users\tester\AppData\Roaming\osdk\config",
            r"c:/users/tester/AppData/Roaming/osdk/config",
            "Z:" + prefix + "/config",
            "z:" + prefix_backslash + r"\config",
            "Z:" + prefix,
        )
        rejected = (
            r"D:\users\tester\AppData\Roaming\osdk\config",
            r"d:/users/tester/AppData/Roaming/osdk/config",
            r"C:\\users\tester\AppData\Roaming\osdk\config",
            r"C://users/tester/AppData/Roaming/osdk/config",
            r"C:\users\\tester\AppData\Roaming\osdk\config",
            r"C:\users\tester\..\outside\osdk\config",
            "Z:" + prefix_backslash + r"\..\outside\osdk\config",
            "Z:" + prefix + "-other/config",
            "Z:" + prefix + "2/config",
        )
        for resolved in allowed:
            with self.subTest(resolved=resolved, expected="allowed"):
                self.assertEqual(
                    helper._windows_config_write_allowed(resolved, env),
                    (True, ""),
                )
        for resolved in rejected:
            with self.subTest(resolved=resolved, expected="rejected"):
                permitted, reason = helper._windows_config_write_allowed(
                    resolved, env
                )
                self.assertFalse(permitted)
                self.assertIn("outside WINEPREFIX", reason)
        # A marker alone is not an identity: a normal checkout is refused.
        self.assertFalse(helper._windows_config_write_allowed(allowed[0], {})[0])
        # A native CI runner is disposable by construction.
        self.assertTrue(
            helper._windows_config_write_allowed(
                allowed[0],
                {"GITHUB_ACTIONS": "true", "RUNNER_TEMP": "/tmp/runner"},
            )[0]
        )

    @unittest.skipUnless(
        os.name == "nt",
        "Windows resolves the config directory from a known folder, not HOME/XDG",
    )
    def test_windows_default_configuration_pin_reaches_the_bootstrap_cli(self):
        # Real Windows wiring: the caller's CLI and the helper must resolve the
        # same default directory through the Roaming AppData known folder, even
        # when `APPDATA` is rewritten, and `_bootstrap_env` must isolate manager
        # state while inheriting exactly that directory. HOME/XDG cannot redirect
        # the known folder, so this writes the profile's real config. It runs
        # only where the caller opts in with OSDK_CARGO_SOURCE_WINDOWS_WRITE=1
        # and the target is provably disposable: under Wine the resolved
        # directory must map inside WINEPREFIX, on a CI runner GITHUB_ACTIONS and
        # RUNNER_TEMP identify a throw-away profile. A normal checkout skips it,
        # and an explicit OSDK_CONFIG_DIR is never discarded to reach the default.
        if os.environ.get("OSDK_CARGO_SOURCE_WINDOWS_WRITE") != "1":
            self.skipTest(
                "refusing to write the daily Windows osdk config; run the "
                "dedicated isolated-profile check"
            )
        if os.environ.get("OSDK_CONFIG_DIR"):
            self.skipTest(
                "OSDK_CONFIG_DIR is set; the default-directory path is not under test"
            )
        osdk = real_osdk()
        if osdk is None:
            self.skipTest("no genuine osdk CLI on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            rewritten = root / "rewritten-appdata"
            rewritten.mkdir()
            env = dict(os.environ)
            env["APPDATA"] = str(rewritten)
            resolved = helper._caller_osdk_config_dir(env)
            self.assertTrue(resolved, "no Roaming AppData known folder")
            self.assertNotEqual(
                Path(resolved),
                rewritten / "osdk" / "config",
                "a rewritten APPDATA must not move the caller's directory",
            )
            allowed, reason = helper._windows_config_write_allowed(resolved, env)
            if not allowed:
                self.skipTest(reason)
            config_file = Path(resolved) / "config.toml"
            before = config_file.read_bytes() if config_file.is_file() else None
            try:
                pinned = subprocess.run(
                    [osdk, "source", "pin", "cargo:anstyle-parse", "crates-io"],
                    env=env,
                    cwd=str(root),
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertEqual(pinned.returncode, 0, pinned.stderr)
                self.assertTrue(config_file.is_file())
                added = subprocess.run(
                    [
                        osdk,
                        "source",
                        "add",
                        "cargo:anstyle-parse",
                        "--id",
                        "corp-mirror",
                        "--download-url",
                        "https://mirror.example.test/crates",
                        "--index-url",
                        "sparse+https://mirror.example.test/index/",
                    ],
                    env=env,
                    cwd=str(root),
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertEqual(added.returncode, 0, added.stderr)
                bootstrap_root = root / "bootstrap"
                for directory in (
                    Path("home"),
                    Path("tmp"),
                    Path("osdk") / "config",
                    Path("xdg-config"),
                ):
                    (bootstrap_root / directory).mkdir(parents=True, exist_ok=True)
                # Drive the real helper rather than hand-building the env: the
                # caller env has no OSDK_CONFIG_DIR, so the known folder must be
                # resolved before HOME/XDG are replaced.
                with mock.patch.dict(os.environ, env, clear=True):
                    bootstrap = helper._bootstrap_env(bootstrap_root, user_config=True)
                self.assertEqual(Path(bootstrap["HOME"]), bootstrap_root / "home")
                self.assertNotEqual(
                    Path(bootstrap["HOME"]), Path(env.get("HOME", ""))
                )
                self.assertEqual(
                    Path(bootstrap["XDG_CONFIG_HOME"]), bootstrap_root / "xdg-config"
                )
                self.assertEqual(Path(bootstrap["OSDK_CONFIG_DIR"]), Path(resolved))
                listed = subprocess.run(
                    [osdk, "source", "list", "cargo:anstyle-parse"],
                    env=bootstrap,
                    cwd=str(root),
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertEqual(listed.returncode, 0, listed.stderr)
                self.assertIn("[pinned]", listed.stdout)
                self.assertIn("corp-mirror", listed.stdout)
                # Red control: the rewritten APPDATA directory has no pin.
                self.assertFalse((rewritten / "osdk" / "config" / "config.toml").is_file())
                control = dict(bootstrap)
                control["OSDK_CONFIG_DIR"] = str(rewritten / "osdk" / "config")
                unlisted = subprocess.run(
                    [osdk, "source", "list", "cargo:anstyle-parse"],
                    env=control,
                    cwd=str(root),
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertEqual(unlisted.returncode, 0, unlisted.stderr)
                self.assertNotIn("[pinned]", unlisted.stdout)
                self.assertNotIn("corp-mirror", unlisted.stdout)
            finally:
                if before is None:
                    config_file.unlink(missing_ok=True)
                else:
                    config_file.write_bytes(before)


class StrictWindowsConfigEntryTests(unittest.TestCase):
    def test_named_entry_rejects_a_non_windows_host(self):
        with mock.patch("sys.stderr", new_callable=io.StringIO) as error:
            code = run_strict_windows_config(
                {"OSDK_CARGO_SOURCE_WINDOWS_WRITE": "1"}, host_os="posix"
            )
        self.assertNotEqual(code, 0)
        self.assertIn("requires Windows", error.getvalue())

    def test_named_entry_rejects_a_missing_opt_in(self):
        with mock.patch("sys.stderr", new_callable=io.StringIO) as error:
            code = run_strict_windows_config({}, host_os="nt")
        self.assertNotEqual(code, 0)
        self.assertIn("osdk run cargo-source-windows-config", error.getvalue())

    def test_named_entry_rejects_an_explicit_config(self):
        with mock.patch("sys.stderr", new_callable=io.StringIO) as error:
            code = run_strict_windows_config(
                {
                    "OSDK_CARGO_SOURCE_WINDOWS_WRITE": "1",
                    "OSDK_CONFIG_DIR": (
                        r"C:\Users\tester\AppData\Roaming\osdk\config"
                    ),
                },
                host_os="nt",
            )
        self.assertNotEqual(code, 0)
        self.assertIn("unset OSDK_CONFIG_DIR", error.getvalue())

    def test_named_entry_rejects_an_ordinary_identity(self):
        with mock.patch("sys.stderr", new_callable=io.StringIO) as error:
            code = run_strict_windows_config(
                {"OSDK_CARGO_SOURCE_WINDOWS_WRITE": "1"},
                host_os="nt",
                resolved=r"C:\Users\tester\AppData\Roaming\osdk\config",
            )
        self.assertNotEqual(code, 0)
        self.assertIn("no disposable identity", error.getvalue())

    def test_named_entry_rejects_an_all_skipped_result(self):
        class SkippedCase(unittest.TestCase):
            @unittest.skip("mutation control")
            def runTest(self):
                self.fail("the skipped test body must not run")

        result = unittest.TestResult()
        SkippedCase().run(result)
        self.assertEqual(result.testsRun, 1)
        self.assertEqual(len(result.skipped), 1)
        self.assertNotEqual(strict_test_result_code(result), 0)

    def test_named_entry_rejects_an_empty_result(self):
        result = unittest.TestResult()
        self.assertEqual(result.testsRun, 0)
        self.assertNotEqual(strict_test_result_code(result), 0)

    def test_named_task_and_ci_share_the_strict_entry(self):
        config = tomllib.loads((HERE.parent / "osdk.toml").read_text(encoding="utf-8"))
        task = config["tasks"]["cargo-source-windows-config"]
        self.assertEqual(
            task["run"],
            "python scripts/test-cargo-source.py --strict-windows-config",
        )
        self.assertEqual(task["env"]["OSDK_CARGO_SOURCE_WINDOWS_WRITE"], "1")
        workflow = (HERE.parent / ".github" / "workflows" / "ci.yml").read_text(
            encoding="utf-8"
        )
        step = workflow.split("      - name: cargo source default-config write check", 1)[1].split(
            "\n      - ", 1
        )[0]
        self.assertIn("osdk run cargo-source-windows-config", step)
        # Unsetting the Action's config also discards any stored project trust.
        self.assertIn("OSDK_TRUSTED_CONFIG_PATHS: ${{ github.workspace }}", step)
        self.assertNotIn(
            "python scripts/test-cargo-source.py " + STRICT_WINDOWS_CONFIG_TEST,
            workflow,
        )


class PreparedReuseTests(unittest.TestCase):
    def setUp(self):
        self._previous_cwd = os.getcwd()
        self._isolated_cwd = tempfile.TemporaryDirectory()
        os.chdir(self._isolated_cwd.name)

    def tearDown(self):
        os.chdir(self._previous_cwd)
        self._isolated_cwd.cleanup()

    def namespace(self, **overrides):
        values = {
            "osdk": "osdk",
            "project_root": HERE.parent,
            "timeout": 1.0,
            "cargo": "/fake/cargo",
            "command": ["build", "--workspace"],
            "cargo_home": [],
        }
        values.update(overrides)
        return argparse.Namespace(**values)

    def test_reads_the_index_from_a_prepared_block(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            helper.merge_source_block(
                cargo_home / "config.toml", "sparse+https://mirror.example.test/index/"
            )
            source = helper.read_prepared_source({"CARGO_HOME": str(cargo_home)})
        self.assertEqual(source, "sparse+https://mirror.example.test/index/")

    def test_a_native_source_is_not_a_prepared_block(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            write(
                cargo_home / "config.toml",
                '[source.crates-io]\nreplace-with = "internal"\n',
            )
            source = helper.read_prepared_source({"CARGO_HOME": str(cargo_home)})
        self.assertIsNone(source)

    def test_a_missing_record_means_never_prepared(self):
        # An empty CARGO_HOME and an official-source prepare both leave no
        # replacement block; the record is what tells them apart.
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            cargo_home.mkdir()
            self.assertIsNone(
                helper.read_prepared_source({"CARGO_HOME": str(cargo_home)})
            )

    def test_official_prepare_is_recorded_and_reused(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            env = {"PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", helper.OFFICIAL_INDEX),
            ):
                code = helper.command_prepare(
                    self.namespace(cargo_home=[str(cargo_home)])
                )
            self.assertEqual(code, 0)
            # The official index still writes no source replacement.
            self.assertFalse((cargo_home / "config.toml").exists())
            self.assertEqual(
                helper.read_prepared_source({"CARGO_HOME": str(cargo_home)}),
                helper.OFFICIAL_INDEX,
            )

            completed = mock.Mock(returncode=0)
            run_env = {
                "CARGO_HOME": str(cargo_home),
                "PATH": os.environ.get("PATH", ""),
            }
            with mock.patch.dict(os.environ, run_env, clear=True), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ), mock.patch.object(helper.subprocess, "run", return_value=completed) as run:
                code = helper.command_run(self.namespace())
            self.assertEqual(code, 0)
            self.assertEqual(
                run.call_args.args[0], ["/fake/cargo", "build", "--workspace"]
            )
            self.assertNotIn("OSDK_CARGO_SOURCE_CONFIG", run.call_args.kwargs["env"])

    def test_run_reuses_prepare_instead_of_selecting_again(self):
        completed = mock.Mock(returncode=0)
        captured = {}

        def fake_run(command, env=None, stdin=None):
            # The temporary config only exists while the command runs.
            captured["config"] = Path(env["OSDK_CARGO_SOURCE_CONFIG"]).read_text(
                encoding="utf-8"
            )
            captured["command"] = command
            return completed

        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            helper.merge_source_block(
                cargo_home / "config.toml", "sparse+https://mirror.example.test/index/"
            )
            env = {"CARGO_HOME": str(cargo_home), "PATH": os.environ.get("PATH", "")}
            with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(
                helper, "select_source", side_effect=AssertionError("must not select")
            ), mock.patch.object(helper.subprocess, "run", side_effect=fake_run):
                code = helper.command_run(
                    self.namespace(cargo="", command=["python", "scripts/test-workspace.py"])
                )
            self.assertEqual(code, 0)
            self.assertEqual(
                captured["command"], ["python", "scripts/test-workspace.py"]
            )
            self.assertIn(
                "sparse+https://mirror.example.test/index/", captured["config"]
            )

    def test_a_stale_prepared_block_is_replaced_by_prepare(self):
        with tempfile.TemporaryDirectory() as temporary:
            cargo_home = Path(temporary) / "cargo"
            helper.merge_source_block(
                cargo_home / "config.toml", "sparse+https://old.example.test/index/"
            )
            with mock.patch.dict(
                os.environ, {"PATH": os.environ.get("PATH", "")}, clear=True
            ), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", "sparse+https://new.example.test/index/"),
            ):
                code = helper.command_prepare(
                    self.namespace(cargo_home=[str(cargo_home)])
                )
            self.assertEqual(code, 0)
            text = (cargo_home / "config.toml").read_text(encoding="utf-8")
            self.assertIn("sparse+https://new.example.test/index/", text)
            self.assertNotIn("old.example.test", text)


class WineConfigTests(unittest.TestCase):
    """The Wine test copies a prepared config into an isolated CARGO_HOME.

    The copy must merge the generated block, not append it: a second
    `[source.crates-io]` table makes Cargo reject the file with a duplicate-key
    error before any test runs.
    """

    mirror = "sparse+https://mirror.example.test/index/"

    def setUp(self):
        # Native detection walks the current directory's ancestors; run outside
        # the developer's home so a real `~/.cargo/config.toml` cannot turn the
        # wrapped command into the native branch.
        self._previous_cwd = os.getcwd()
        self._isolated_cwd = tempfile.TemporaryDirectory()
        os.chdir(self._isolated_cwd.name)

    def tearDown(self):
        os.chdir(self._previous_cwd)
        self._isolated_cwd.cleanup()

    def prepared_config(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            "[net]\ngit-fetch-with-cli = true\n\n" + helper.render_block(self.mirror),
            encoding="utf-8",
        )

    def merge_config(self, target: Path, source: Path) -> int:
        return helper.command_merge_config(
            argparse.Namespace(target=str(target), source=str(source))
        )

    def test_merge_replaces_a_generated_block_and_keeps_other_sections(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            target = root / "cargo" / "config.toml"
            helper.merge_source_block(
                target, "sparse+https://old.example.test/index/"
            )
            with target.open("a", encoding="utf-8") as handle:
                handle.write("\n[net]\ngit-fetch-with-cli = true\n")
            source = root / "selected.toml"
            source.write_text(helper.render_block(self.mirror), encoding="utf-8")
            code = self.merge_config(target, source)
            text = target.read_text(encoding="utf-8")
        self.assertEqual(code, 0)
        self.assertEqual(text.count("[source.crates-io]"), 1)
        self.assertEqual(text.count(f"[source.{helper.SELECTED_SOURCE_ID}]"), 1)
        self.assertNotIn("old.example.test", text)
        self.assertIn(self.mirror, text)
        self.assertIn("[net]", text)

    def test_shell_helper_merges_into_an_isolated_home(self):
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("no bash on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            toolchain = root / "toolchain"
            target = root / "isolated"
            target.mkdir()
            self.prepared_config(toolchain / "config.toml")
            source = root / "selected.toml"
            source.write_text(helper.render_block(self.mirror), encoding="utf-8")
            env = {
                key: value
                for key, value in os.environ.items()
                if not key.startswith("CARGO_")
            }
            env["OSDK_CARGO_SOURCE_PYTHON"] = sys.executable
            completed = subprocess.run(
                [
                    bash,
                    str(HERE / "wine-cargo-source.sh"),
                    str(toolchain),
                    str(target),
                    str(source),
                ],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            text = (target / "config.toml").read_text(encoding="utf-8")
        self.assertEqual(text.count("[source.crates-io]"), 1)
        self.assertEqual(text.count(f"[source.{helper.SELECTED_SOURCE_ID}]"), 1)
        self.assertIn(self.mirror, text)

    def test_shell_helper_leaves_a_shared_home_untouched(self):
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("no bash on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            home = root / "cargo"
            self.prepared_config(home / "config.toml")
            original = (home / "config.toml").read_bytes()
            source = root / "selected.toml"
            source.write_text(helper.render_block(self.mirror), encoding="utf-8")
            env = {
                key: value
                for key, value in os.environ.items()
                if not key.startswith("CARGO_")
            }
            env["OSDK_CARGO_SOURCE_PYTHON"] = sys.executable
            completed = subprocess.run(
                [
                    bash,
                    str(HERE / "wine-cargo-source.sh"),
                    str(home),
                    str(home),
                    str(source),
                ],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertEqual((home / "config.toml").read_bytes(), original)
        self.assertIn("sharing", completed.stderr)

    def test_prepare_then_wrapped_run_then_isolated_wine_home(self):
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("no bash on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            toolchain = root / "toolchain"
            target = root / "isolated"
            target.mkdir()
            namespace = argparse.Namespace(
                osdk="osdk",
                project_root=HERE.parent,
                timeout=1.0,
                cargo_home=[str(toolchain)],
            )
            with mock.patch.dict(
                os.environ,
                {"PATH": os.environ.get("PATH", ""), "CARGO_HOME": str(toolchain)},
                clear=True,
            ), mock.patch.object(
                helper,
                "select_source",
                return_value=("anstyle-parse", "1.0.0", self.mirror),
            ):
                code = helper.command_prepare(namespace)
            self.assertEqual(code, 0)
            # `run` writes its temporary config and exports it; the Wine script
            # hands that path to the shell helper, exactly as it does in place.
            namespace.cargo = ""
            namespace.command = [
                bash,
                "-c",
                'exec "$0" "$1" "$2" "$OSDK_CARGO_SOURCE_CONFIG"',
                str(HERE / "wine-cargo-source.sh"),
                str(toolchain),
                str(target),
            ]
            with mock.patch.dict(
                os.environ,
                {"PATH": os.environ.get("PATH", ""), "CARGO_HOME": str(toolchain)},
                clear=True,
            ):
                code = helper.command_run(namespace)
            self.assertEqual(code, 0)
            text = (target / "config.toml").read_text(encoding="utf-8")
        self.assertEqual(text.count("[source.crates-io]"), 1)
        self.assertEqual(text.count(f"[source.{helper.SELECTED_SOURCE_ID}]"), 1)
        self.assertIn(self.mirror, text)

    def test_real_cargo_reads_the_merged_wine_config(self):
        cargo = real_cargo()
        bash = shutil.which("bash")
        if cargo is None or bash is None:
            self.skipTest("no genuine cargo or bash on PATH")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            toolchain = root / "toolchain"
            target = root / "isolated"
            target.mkdir()
            self.prepared_config(toolchain / "config.toml")
            source = root / "selected.toml"
            source.write_text(helper.render_block(self.mirror), encoding="utf-8")
            base = {
                key: value
                for key, value in os.environ.items()
                if not key.startswith("CARGO_")
                and not key.startswith("OSDK_ORIG_CARGO_HOME")
            }
            base["OSDK_CARGO_SOURCE_PYTHON"] = sys.executable
            merged = subprocess.run(
                [
                    bash,
                    str(HERE / "wine-cargo-source.sh"),
                    str(toolchain),
                    str(target),
                    str(source),
                ],
                env=base,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(merged.returncode, 0, merged.stderr)
            # Run from a directory outside the home ancestry: a config in an
            # ancestor `.cargo` would otherwise be merged in and mask the
            # file under test.
            child = {
                key: value
                for key, value in base.items()
                if not key.startswith("CARGO_HOME")
            }
            child["CARGO_HOME"] = str(target)
            child["HOME"] = str(root / "home")
            child["RUSTUP_HOME"] = os.environ.get(
                "RUSTUP_HOME", str(Path.home() / ".rustup")
            )
            completed = subprocess.run(
                [cargo, "-Zunstable-options", "config", "get", "source"],
                env={**child, "RUSTC_BOOTSTRAP": "1"},
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn(self.mirror, completed.stdout)
        self.assertEqual(completed.stdout.count("source.crates-io.replace-with"), 1)


def _loopback_auth_registry(
    openssl: str, root: Path, *, auth_required: bool = True
) -> dict:
    """A loopback HTTPS sparse registry, authenticated unless told otherwise.

    Mirrors scripts/test-pypi-native-install.py: the CA certificate is trusted
    only by the child process (`CARGO_HTTP_CAINFO`), never the host store. The
    single crate is served from memory and the request log records the
    `Authorization` header so a test can prove the token reached Cargo. With
    `auth_required=False` the same registry answers anonymously, which models a
    prepared public mirror that carries no credentials.
    """
    cert = root / "ca.crt"
    key = root / "ca.key"
    subprocess.run(
        [
            openssl,
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            str(key),
            "-out",
            str(cert),
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
        ],
        check=True,
        capture_output=True,
    )
    crate = root / "crate"
    (crate / "src").mkdir(parents=True)
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "loopdep"\nversion = "0.1.0"\nedition = "2021"\n',
        encoding="utf-8",
    )
    (crate / "src" / "lib.rs").write_text("pub fn x() -> u32 { 1 }\n", encoding="utf-8")
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w:gz") as tar:
        for path in sorted(crate.rglob("*")):
            if path.is_file():
                tar.add(
                    str(path), arcname="loopdep-0.1.0/" + str(path.relative_to(crate))
                )
    archive_bytes = archive.getvalue()
    checksum = hashlib.sha256(archive_bytes).hexdigest()
    index_line = (
        json.dumps(
            {
                "name": "loopdep",
                "vers": "0.1.0",
                "deps": [],
                "cksum": checksum,
                "features": {},
                "yanked": False,
            }
        ).encode()
        + b"\n"
    )
    token = "sekret-token"
    requests: list[tuple[str, str | None]] = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def _send(self, code, body, content_type="application/octet-stream"):
            self.send_response(code)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            requests.append((self.path, self.headers.get("Authorization")))
            if auth_required and self.headers.get("Authorization") is None:
                self._send(401, b"auth required", "text/plain")
                return
            if self.path == "/index/config.json":
                body = json.dumps(
                    {
                        "dl": f"https://127.0.0.1:{self.server.server_port}/dl",
                        "api": None,
                        "auth-required": auth_required,
                    }
                ).encode()
                self._send(200, body, "application/json")
                return
            if self.path == "/index/lo/op/loopdep":
                self._send(200, index_line, "text/plain")
                return
            if self.path.endswith("/download"):
                self._send(200, archive_bytes)
                return
            self._send(404, b"not found")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(str(cert), str(key))
    server.socket = context.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return {
        "server": server,
        "port": server.server_port,
        "cert": cert,
        "checksum": checksum,
        "token": token,
        "requests": requests,
    }


def _digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class WineCredentialTests(unittest.TestCase):
    """The isolated Wine Cargo home must keep token-authenticated sources working.

    `wine-cargo-source.sh` copies the caller's Cargo configuration into a
    separate home so the cross build never rewrites the original. Cargo reads a
    registry token from `credentials.toml`/`credentials` in that same home, so a
    config-only copy makes a credential-authenticated registry fail with
    `no token found`. The positive cases drive the helper's native branch, then
    the Wine preparation, then a real `cargo fetch` against a loopback
    `auth-required` registry. The red control drops the credentials.
    """

    def setUp(self):
        self._previous_cwd = os.getcwd()
        self._isolated_cwd = tempfile.TemporaryDirectory()
        os.chdir(self._isolated_cwd.name)
        self.root = Path(self._isolated_cwd.name)
        self.cargo = real_cargo()
        self.bash = shutil.which("bash")
        self.openssl = shutil.which("openssl")
        if os.name == "nt":
            self.skipTest("the Wine home helper is a bash script")
        if self.cargo is None or self.bash is None or self.openssl is None:
            self.skipTest("needs a genuine cargo, bash and openssl")
        self._servers: list = []

    def tearDown(self):
        for server in self._servers:
            server.shutdown()
            server.server_close()
        os.chdir(self._previous_cwd)
        self._isolated_cwd.cleanup()

    def start_registry(self) -> dict:
        registry = _loopback_auth_registry(self.openssl, self.root)
        self._servers.append(registry["server"])
        return registry

    def config_text(self, port: int) -> str:
        base = f"sparse+https://127.0.0.1:{port}/index/"
        return (
            '[source.crates-io]\nreplace-with = "company"\n\n'
            f'[source.company]\nregistry = "{base}"\n\n'
            f'[registries.company]\nindex = "{base}"\n'
            'credential-provider = "cargo:token"\n'
        )

    def credentials_text(self, token: str) -> str:
        return f'[registries.company]\ntoken = "{token}"\n'

    def project(self, checksum: str) -> Path:
        project = self.root / "project"
        (project / "src").mkdir(parents=True)
        (project / "src" / "lib.rs").write_text(
            "pub fn y() -> u32 { 2 }\n", encoding="utf-8"
        )
        (project / "Cargo.toml").write_text(
            '[package]\nname = "proj"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[dependencies]\nloopdep = "0.1.0"\n',
            encoding="utf-8",
        )
        (project / "Cargo.lock").write_text(
            "version = 4\n\n"
            '[[package]]\nname = "loopdep"\nversion = "0.1.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            f'checksum = "{checksum}"\n\n'
            '[[package]]\nname = "proj"\nversion = "0.1.0"\ndependencies = [\n "loopdep",\n]\n',
            encoding="utf-8",
        )
        return project

    def run_through_helper(
        self, registry: dict, project: Path, target: Path, caller_home: Path, explicit: bool
    ) -> int:
        """Native branch -> Wine home copy -> real `cargo fetch` in the copy."""
        script = (
            "set -euo pipefail\n"
            'toolchain_home="${CARGO_HOME:-$HOME/.cargo}"\n'
            'bash "$1" "$toolchain_home" "$2"\n'
            'CARGO_HOME="$2" cargo fetch --locked --manifest-path "$3/Cargo.toml"\n'
        )
        env = {
            "HOME": str(self.root / "home"),
            "PATH": os.pathsep.join([str(Path(self.cargo).parent), "/usr/bin", "/bin"]),
            # The managed task environment redirects CARGO_HOME; the caller's
            # own value is recorded in OSDK_ORIG_* and restored by the helper.
            "CARGO_HOME": str(self.root / "managed-cargo"),
            "OSDK_ORIG_CARGO_HOME_SET": "1",
            "CARGO_HTTP_CAINFO": str(registry["cert"]),
            "CARGO_NET_RETRY": "0",
            "CARGO_TERM_COLOR": "never",
            "OSDK_CARGO_SOURCE_PYTHON": sys.executable,
        }
        # A rustup proxy needs a toolchain selection; the temporary project has
        # no rust-toolchain.toml of its own. Point it at the real rustup home
        # (read-only) so it execs the installed toolchain instead of trying to
        # download one into the isolated HOME.
        rustup_home = os.environ.get("RUSTUP_HOME") or str(
            Path(os.environ.get("HOME", str(Path.home()))) / ".rustup"
        )
        if Path(rustup_home).is_dir():
            env["RUSTUP_HOME"] = rustup_home
        channel = repository_channel()
        if channel:
            env["RUSTUP_TOOLCHAIN"] = channel
        if explicit:
            env["OSDK_ORIG_CARGO_HOME_PRESENT"] = "1"
            env["OSDK_ORIG_CARGO_HOME"] = str(caller_home)
        else:
            env["OSDK_ORIG_CARGO_HOME_PRESENT"] = "0"
            env["HOME"] = str(caller_home)
        namespace = argparse.Namespace(
            osdk="osdk",
            project_root=HERE.parent,
            timeout=1.0,
            cargo=None,
            command=[
                self.bash,
                "-c",
                script,
                "wine",
                str(HERE / "wine-cargo-source.sh"),
                str(target),
                str(project),
            ],
        )
        with mock.patch.dict(os.environ, env, clear=True):
            return helper.command_run(namespace)

    def assert_token_reached(self, registry: dict) -> None:
        # Cargo probes config.json unauthenticated; the index and archive
        # requests must carry the token once auth-required is advertised.
        index = [
            auth for path, auth in registry["requests"] if path == "/index/lo/op/loopdep"
        ]
        archive = [
            auth for path, auth in registry["requests"] if path.endswith("/download")
        ]
        self.assertEqual(len(index), 1)
        self.assertEqual(len(archive), 1)
        for auth in index + archive:
            self.assertIsNotNone(auth)
            self.assertIn(registry["token"], auth)

    def test_default_home_credentials_survive_the_wine_copy(self):
        registry = self.start_registry()
        project = self.project(registry["checksum"])
        home = self.root / "home"
        (home / ".cargo").mkdir(parents=True)
        config = home / ".cargo" / "config.toml"
        credentials = home / ".cargo" / "credentials.toml"
        config.write_text(self.config_text(registry["port"]), encoding="utf-8")
        credentials.write_text(
            self.credentials_text(registry["token"]), encoding="utf-8"
        )
        os.chmod(credentials, 0o600)
        config_before = _digest(config)
        credentials_before = _digest(credentials)
        target = self.root / "wine-cargo"

        code = self.run_through_helper(registry, project, target, home, explicit=False)

        self.assertEqual(code, 0)
        self.assertEqual(_digest(config), config_before)
        self.assertEqual(_digest(credentials), credentials_before)
        copied = target / "credentials.toml"
        self.assertTrue(copied.is_file())
        self.assertEqual(stat.S_IMODE(os.stat(copied).st_mode), 0o600)
        self.assert_token_reached(registry)

    def test_explicit_cargo_home_credentials_survive_the_wine_copy(self):
        registry = self.start_registry()
        project = self.project(registry["checksum"])
        explicit = self.root / "explicit-cargo"
        explicit.mkdir()
        config = explicit / "config.toml"
        credentials = explicit / "credentials.toml"
        config.write_text(self.config_text(registry["port"]), encoding="utf-8")
        credentials.write_text(
            self.credentials_text(registry["token"]), encoding="utf-8"
        )
        os.chmod(credentials, 0o600)
        config_before = _digest(config)
        credentials_before = _digest(credentials)
        target = self.root / "wine-cargo"

        code = self.run_through_helper(registry, project, target, explicit, explicit=True)

        self.assertEqual(code, 0)
        self.assertEqual(_digest(config), config_before)
        self.assertEqual(_digest(credentials), credentials_before)
        self.assertTrue((target / "credentials.toml").is_file())
        self.assert_token_reached(registry)

    def test_config_without_credentials_fails(self):
        # Red control: the copy must carry the token file. With only the config
        # the same fetch fails, which is the defect this covers.
        registry = self.start_registry()
        project = self.project(registry["checksum"])
        home = self.root / "home"
        (home / ".cargo").mkdir(parents=True)
        (home / ".cargo" / "config.toml").write_text(
            self.config_text(registry["port"]), encoding="utf-8"
        )
        target = self.root / "wine-cargo"

        code = self.run_through_helper(registry, project, target, home, explicit=False)

        self.assertNotEqual(code, 0)
        self.assertFalse((target / "credentials.toml").is_file())

    def caller_home(self, port: int) -> Path:
        caller = self.root / "caller-cargo"
        caller.mkdir()
        (caller / "config.toml").write_text(
            self.config_text(port), encoding="utf-8"
        )
        return caller

    def write_credential(self, home: Path, name: str, token: str) -> Path:
        path = home / name
        path.write_text(self.credentials_text(token), encoding="utf-8")
        os.chmod(path, 0o600)
        return path

    def fetch_phase(self, registry, project, target, caller) -> int:
        # A cached index/archive would answer without a new token request, so
        # clear the copy's download cache and the request log for every phase.
        shutil.rmtree(target / "registry", ignore_errors=True)
        registry["requests"].clear()
        return self.run_through_helper(registry, project, target, caller, explicit=True)

    def assert_only_token(self, registry, token: str) -> None:
        auths = [auth for _, auth in registry["requests"] if auth is not None]
        self.assertGreaterEqual(len(auths), 2, registry["requests"])
        for auth in auths:
            self.assertIn(token, auth)
            for stale in ("token-one", "token-two", "token-three", "token-four"):
                if stale != token:
                    self.assertNotIn(stale, auth)

    def fetch_direct(self, registry, project, home: Path) -> tuple[int, set[str]]:
        """Fetch with Cargo reading `home` directly, to learn its own choice."""
        (self.root / "direct-home").mkdir(exist_ok=True)
        env = {
            "HOME": str(self.root / "direct-home"),
            "PATH": os.pathsep.join([str(Path(self.cargo).parent), "/usr/bin", "/bin"]),
            "CARGO_HOME": str(home),
            "CARGO_HTTP_CAINFO": str(registry["cert"]),
            "CARGO_NET_RETRY": "0",
            "CARGO_TERM_COLOR": "never",
        }
        rustup_home = os.environ.get("RUSTUP_HOME") or str(
            Path(os.environ.get("HOME", str(Path.home()))) / ".rustup"
        )
        if Path(rustup_home).is_dir():
            env["RUSTUP_HOME"] = rustup_home
        channel = repository_channel()
        if channel:
            env["RUSTUP_TOOLCHAIN"] = channel
        registry["requests"].clear()
        completed = subprocess.run(
            [
                self.cargo,
                "fetch",
                "--locked",
                "--manifest-path",
                str(project / "Cargo.toml"),
            ],
            env=env,
            cwd=str(self.root),
            capture_output=True,
            text=True,
            timeout=240,
        )
        return completed.returncode, {
            auth for _, auth in registry["requests"] if auth is not None
        }

    def test_reused_wine_home_syncs_rotated_credentials(self):
        # A reusable target home keeps files from earlier runs. When the caller
        # moves `credentials` -> `credentials.toml` and rotates the token, the
        # old copy must disappear: Cargo prefers `credentials` when both exist
        # and would keep sending the stale token.
        registry = self.start_registry()
        project = self.project(registry["checksum"])
        caller = self.caller_home(registry["port"])
        target = self.root / "wine-cargo"
        config_before = _digest(caller / "config.toml")

        legacy = self.write_credential(caller, "credentials", "token-one")
        legacy_before = _digest(legacy)
        self.assertEqual(self.fetch_phase(registry, project, target, caller), 0)
        self.assertTrue((target / "credentials").is_file())
        self.assertFalse((target / "credentials.toml").exists())
        self.assert_only_token(registry, "token-one")
        self.assertEqual(
            stat.S_IMODE(os.stat(target / "credentials").st_mode), 0o600
        )
        self.assertEqual(_digest(legacy), legacy_before)

        legacy.unlink()
        modern = self.write_credential(caller, "credentials.toml", "token-two")
        modern_before = _digest(modern)
        self.assertEqual(self.fetch_phase(registry, project, target, caller), 0)
        self.assertFalse((target / "credentials").exists())
        self.assertTrue((target / "credentials.toml").is_file())
        self.assert_only_token(registry, "token-two")
        self.assertEqual(
            stat.S_IMODE(os.stat(target / "credentials.toml").st_mode), 0o600
        )
        self.assertEqual(_digest(modern), modern_before)

        modern.write_text(self.credentials_text("token-three"), encoding="utf-8")
        modern_before = _digest(modern)
        self.assertEqual(self.fetch_phase(registry, project, target, caller), 0)
        self.assert_only_token(registry, "token-three")
        self.assertEqual(_digest(modern), modern_before)

        modern.unlink()
        legacy = self.write_credential(caller, "credentials", "token-four")
        self.assertEqual(self.fetch_phase(registry, project, target, caller), 0)
        self.assertFalse((target / "credentials.toml").exists())
        self.assertTrue((target / "credentials").is_file())
        self.assert_only_token(registry, "token-four")

        self.assertEqual(_digest(caller / "config.toml"), config_before)

    def test_reused_wine_home_drops_deleted_credentials(self):
        registry = self.start_registry()
        project = self.project(registry["checksum"])
        caller = self.caller_home(registry["port"])
        target = self.root / "wine-cargo"

        self.write_credential(caller, "credentials.toml", "token-one")
        self.assertEqual(self.fetch_phase(registry, project, target, caller), 0)
        self.assertTrue((target / "credentials.toml").is_file())

        (caller / "credentials.toml").unlink()
        code = self.fetch_phase(registry, project, target, caller)

        self.assertNotEqual(code, 0)
        self.assertFalse((target / "credentials.toml").exists())
        self.assertFalse((target / "credentials").exists())
        self.assertTrue(
            all(
                "token-one" not in (auth or "")
                for _, auth in registry["requests"]
            ),
            registry["requests"],
        )

    def test_both_credential_files_keep_cargo_precedence(self):
        # Cargo has its own rule when both files exist. The copy must preserve
        # both files and therefore the same token choice; learn that choice by
        # letting the real Cargo read the caller's home first instead of
        # hard-coding the rule here.
        registry = self.start_registry()
        project = self.project(registry["checksum"])
        caller = self.caller_home(registry["port"])
        self.write_credential(caller, "credentials", "token-one")
        self.write_credential(caller, "credentials.toml", "token-two")
        target = self.root / "wine-cargo"

        native_code, native_tokens = self.fetch_direct(registry, project, caller)
        self.assertEqual(native_code, 0)
        self.assertEqual(len(native_tokens), 1)

        self.assertEqual(self.fetch_phase(registry, project, target, caller), 0)
        self.assertTrue((target / "credentials").is_file())
        self.assertTrue((target / "credentials.toml").is_file())
        copied_tokens = {
            auth for _, auth in registry["requests"] if auth is not None
        }
        self.assertEqual(copied_tokens, native_tokens)


class _OsdkRunEntryBase(unittest.TestCase):
    """Shared plumbing for the real `osdk run` entry tests.

    The managed task environment puts the osdk shim first on `PATH`, and the
    shim replaces `CARGO_HOME` before starting Cargo. The helper must therefore
    start the toolchain's own Cargo and put its `bin` first for the script's
    own Cargo. Subclasses drive that entry and check what Cargo finally reads.
    """

    corp = (
        '[source.crates-io]\nreplace-with = "corp"\n\n'
        '[source.corp]\nregistry = "sparse+https://corp.example.test/index/"\n'
    )

    def setUp(self):
        self._previous_cwd = os.getcwd()
        self._isolated_cwd = tempfile.TemporaryDirectory()
        os.chdir(self._isolated_cwd.name)
        self.root = Path(self._isolated_cwd.name)
        self.project = self.root / "project"
        self.cli = checkout_binary("osdk")
        self.shim = checkout_binary("osdk-shim")
        self.rustup = managed_rustup_home()
        if os.name == "nt":
            self.skipTest("Unix shim layout (symlinks); the .exe lookup is unit-tested")
        if self.cli is None or self.shim is None or self.rustup is None:
            self.skipTest(
                "needs the checkout-built osdk/osdk-shim and a managed rustup"
            )
        self.channel = repository_channel()
        if self.channel is None:
            self.skipTest("no rust-toolchain.toml channel")

    def tearDown(self):
        os.chdir(self._previous_cwd)
        self._isolated_cwd.cleanup()

    def prepare_project(self, fetch_manifest: Path | None = None):
        (self.root / "home" / ".cargo").mkdir(parents=True)
        data = self.root / "osdk" / "data"
        (data / "shims").mkdir(parents=True)
        for name in ("cargo", "rustc"):
            os.symlink(self.shim, data / "shims" / name)
        os.symlink(self.rustup, data / "rustup")
        installs = self.root / "osdk" / "installs"
        (installs / "rust" / self.channel).mkdir(parents=True)
        (installs / "rust" / self.channel / ".osdk-complete").write_text("")
        for directory in ("cache", "config", "store"):
            (self.root / "osdk" / directory).mkdir(parents=True, exist_ok=True)
        self.project.mkdir()
        write(
            self.project / "rust-toolchain.toml",
            f'[toolchain]\nchannel = "{self.channel}"\n',
        )
        probe = self.root / "probe.py"
        if fetch_manifest is None:
            probe_argv = "['cargo', '-Zunstable-options', 'config', 'get', 'source']"
            direct = "cargo -Zunstable-options config get source"
        else:
            probe_argv = (
                "['cargo', 'fetch', '--locked', '--manifest-path', "
                f"{str(fetch_manifest)!r}]"
            )
            direct = f"cargo fetch --locked --manifest-path {fetch_manifest}"
        write(
            probe,
            "import subprocess, sys\n"
            "completed = subprocess.run(\n"
            f"    {probe_argv},\n"
            "    text=True,\n"
            ")\n"
            "print(completed.stdout, end='')\n"
            "sys.exit(completed.returncode)\n",
        )
        helper = f"{sys.executable} {HERE / 'cargo-source.py'} run --"
        write(
            self.project / "osdk.toml",
            f'[tools]\nrust = "{self.channel}"\n\n'
            f'[tasks.direct]\nrun = "{helper} {direct}"\n\n'
            f'[tasks.script]\nrun = "{helper} {sys.executable} {probe}"\n',
        )

    def environment(self, cargo_home: Path | None = None, extra: dict | None = None):
        env = {
            "HOME": str(self.root / "home"),
            "OSDK_DATA_DIR": str(self.root / "osdk" / "data"),
            "OSDK_CACHE_DIR": str(self.root / "osdk" / "cache"),
            "OSDK_CONFIG_DIR": str(self.root / "osdk" / "config"),
            "OSDK_STORE_DIR": str(self.root / "osdk" / "store"),
            "OSDK_INSTALL_DIR": str(self.root / "osdk" / "installs"),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
            "RUSTC_BOOTSTRAP": "1",
        }
        if cargo_home is not None:
            env["CARGO_HOME"] = str(cargo_home)
        if extra:
            env.update(extra)
        return env

    def run_task(self, task: str, env: dict) -> subprocess.CompletedProcess:
        return subprocess.run(
            [str(self.cli), "--yes", "run", task],
            cwd=str(self.project),
            env=env,
            capture_output=True,
            text=True,
            timeout=240,
        )


class OsdkRunEntryTests(_OsdkRunEntryBase):
    def test_default_home_source_survives_the_task_entry(self):
        self.prepare_project()
        write(self.root / "home" / ".cargo" / "config.toml", self.corp)
        for task in ("direct", "script"):
            completed = self.run_task(task, self.environment())
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertIn("corp.example.test", completed.stdout)

    def test_explicit_cargo_home_source_survives_the_task_entry(self):
        self.prepare_project()
        explicit = self.root / "explicit-cargo"
        write(explicit / "config.toml", self.corp)
        for task in ("direct", "script"):
            completed = self.run_task(task, self.environment(cargo_home=explicit))
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertIn("corp.example.test", completed.stdout)

    def test_activated_shell_snapshot_survives_the_task_entry(self):
        self.prepare_project()
        explicit = self.root / "explicit-cargo"
        write(explicit / "config.toml", self.corp)
        snapshot = {
            "OSDK_ORIG_CARGO_HOME_SET": "1",
            "OSDK_ORIG_CARGO_HOME_PRESENT": "1",
            "OSDK_ORIG_CARGO_HOME": str(explicit),
        }
        managed = self.root / "osdk" / "data" / "cargo"
        completed = self.run_task(
            "direct", self.environment(cargo_home=managed, extra=snapshot)
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("corp.example.test", completed.stdout)

    def test_prepared_job_home_is_reused_through_the_task_entry(self):
        self.prepare_project()
        mirror = "sparse+https://mirror.example.test/index/"
        job = self.root / "job-cargo"
        managed = self.root / "osdk" / "data" / "cargo"
        for target in (job, managed):
            helper.merge_source_block(target / "config.toml", mirror)
            helper.write_prepared_record(target, mirror)
        completed = self.run_task("direct", self.environment(cargo_home=job))
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("osdk-selected", completed.stdout)
        self.assertIn("mirror.example.test", completed.stdout)

    def test_the_osdk_shim_is_what_hides_the_source(self):
        # Red control: the shim itself replaces CARGO_HOME, so a direct call
        # cannot see the caller's config. If this ever stops failing, the test
        # above would no longer be exercising the shim.
        self.prepare_project()
        write(self.root / "home" / ".cargo" / "config.toml", self.corp)
        env = self.environment()
        env["PATH"] = os.pathsep.join(
            [str(self.root / "osdk" / "data" / "shims"), "/usr/bin", "/bin"]
        )
        completed = subprocess.run(
            [
                str(self.root / "osdk" / "data" / "shims" / "cargo"),
                "-Zunstable-options",
                "config",
                "get",
                "source",
            ],
            cwd=str(self.project),
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("config value `source` is not set", completed.stderr)


class OsdkRunCredentialTests(_OsdkRunEntryBase):
    """The real `run` entry must keep the caller's source *and* credentials.

    Each environment puts a token-authenticated corporate source and its
    `credentials.toml` in the caller's own Cargo home, then runs both a direct
    task and a task whose script starts its own Cargo against a loopback
    `auth-required` registry. The managed task home must never receive the
    caller's credentials, and the shim red control must drop them.
    """

    def setUp(self):
        super().setUp()
        self.openssl = shutil.which("openssl")
        if self.openssl is None:
            self.skipTest("needs openssl for the loopback registry")
        self._servers: list = []

    def tearDown(self):
        for server in self._servers:
            server.shutdown()
            server.server_close()
        super().tearDown()

    def start_registry(self, *, auth_required: bool = True) -> dict:
        registry = _loopback_auth_registry(
            self.openssl, self.root, auth_required=auth_required
        )
        self._servers.append(registry["server"])
        return registry

    def config_text(self, port: int) -> str:
        base = f"sparse+https://127.0.0.1:{port}/index/"
        return (
            '[source.crates-io]\nreplace-with = "company"\n\n'
            f'[source.company]\nregistry = "{base}"\n\n'
            f'[registries.company]\nindex = "{base}"\n'
            'credential-provider = "cargo:token"\n'
        )

    def credentials_text(self, token: str) -> str:
        return f'[registries.company]\ntoken = "{token}"\n'

    def write_corp(self, directory: Path, registry: dict) -> None:
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "config.toml").write_text(
            self.config_text(registry["port"]), encoding="utf-8"
        )
        credentials = directory / "credentials.toml"
        credentials.write_text(
            self.credentials_text(registry["token"]), encoding="utf-8"
        )
        os.chmod(credentials, 0o600)

    def dep_project(self, checksum: str) -> Path:
        project = self.root / "dep"
        (project / "src").mkdir(parents=True)
        (project / "src" / "lib.rs").write_text(
            "pub fn y() -> u32 { 2 }\n", encoding="utf-8"
        )
        (project / "Cargo.toml").write_text(
            '[package]\nname = "proj"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[dependencies]\nloopdep = "0.1.0"\n',
            encoding="utf-8",
        )
        (project / "Cargo.lock").write_text(
            "version = 4\n\n"
            '[[package]]\nname = "loopdep"\nversion = "0.1.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            f'checksum = "{checksum}"\n\n'
            '[[package]]\nname = "proj"\nversion = "0.1.0"\ndependencies = [\n "loopdep",\n]\n',
            encoding="utf-8",
        )
        return project

    def http_env(self, registry: dict) -> dict:
        return {
            "CARGO_HTTP_CAINFO": str(registry["cert"]),
            "CARGO_NET_RETRY": "0",
            "CARGO_TERM_COLOR": "never",
        }

    def assert_token_reached(self, registry: dict, task: str) -> None:
        index = [
            auth for path, auth in registry["requests"] if path == "/index/lo/op/loopdep"
        ]
        archive = [
            auth for path, auth in registry["requests"] if path.endswith("/download")
        ]
        self.assertTrue(index, f"{task}: {registry['requests']}")
        self.assertTrue(archive, f"{task}: {registry['requests']}")
        for auth in index + archive:
            self.assertIsNotNone(auth, task)
            self.assertIn(registry["token"], auth, task)

    def assert_managed_home_is_clean(self, managed: Path) -> None:
        self.assertFalse((managed / "credentials.toml").is_file())
        self.assertFalse((managed / "credentials").is_file())
        config = managed / "config.toml"
        if config.is_file():
            self.assertNotIn("company", config.read_text(encoding="utf-8"))

    def clear_download_cache(self, cargo_home: Path) -> None:
        """Make the next Cargo run fetch the index and archive again.

        The direct task populates `$CARGO_HOME/registry`; without clearing it
        the script task would reuse that cache, make no new request, and still
        pass when it lost the credentials. Deleting the cache per task makes
        each task prove it can authenticate on its own.
        """
        registry = cargo_home / "registry"
        if registry.is_dir():
            shutil.rmtree(registry)

    def run_environment(self, mode: str) -> None:
        registry = self.start_registry()
        dep = self.dep_project(registry["checksum"])
        self.prepare_project(fetch_manifest=dep / "Cargo.toml")
        managed = self.root / "osdk" / "data" / "cargo"
        if mode == "default":
            expected = self.root / "home" / ".cargo"
            self.write_corp(expected, registry)
            env = self.environment(extra=self.http_env(registry))
        elif mode == "explicit":
            expected = self.root / "explicit-cargo"
            self.write_corp(expected, registry)
            env = self.environment(
                cargo_home=expected, extra=self.http_env(registry)
            )
        else:  # activated shell: the caller's snapshot already names its home
            expected = self.root / "explicit-cargo"
            self.write_corp(expected, registry)
            snapshot = {
                "OSDK_ORIG_CARGO_HOME_SET": "1",
                "OSDK_ORIG_CARGO_HOME_PRESENT": "1",
                "OSDK_ORIG_CARGO_HOME": str(expected),
            }
            env = self.environment(
                cargo_home=managed, extra={**self.http_env(registry), **snapshot}
            )
        credentials_before = _digest(expected / "credentials.toml")
        for task in ("direct", "script"):
            # Each task starts from a clean download cache and an empty request
            # log, so its own run must fetch the index and archive with the
            # token instead of relying on what the previous task downloaded.
            self.clear_download_cache(expected)
            del registry["requests"][:]
            completed = self.run_task(task, env)
            self.assertEqual(
                completed.returncode, 0, completed.stdout + completed.stderr
            )
            self.assert_token_reached(registry, task)
            self.assertEqual(_digest(expected / "credentials.toml"), credentials_before)
            self.assert_managed_home_is_clean(managed)

    def test_script_without_credentials_fails(self):
        # Negative control for the script task: the same probe, with a clean
        # download cache and a caller home that has the source but no token,
        # must fail. This proves the positive script case depends on the
        # credentials rather than on a cache left by the direct task.
        registry = self.start_registry()
        dep = self.dep_project(registry["checksum"])
        self.prepare_project(fetch_manifest=dep / "Cargo.toml")
        expected = self.root / "home" / ".cargo"
        self.write_corp(expected, registry)
        (expected / "credentials.toml").unlink()
        env = self.environment(extra=self.http_env(registry))
        completed = self.run_task("script", env)
        self.assertNotEqual(
            completed.returncode, 0, completed.stdout + completed.stderr
        )
        self.assertTrue(registry["requests"])
        self.assertTrue(
            all(auth is None for _, auth in registry["requests"]),
            registry["requests"],
        )

    def test_default_home_credentials_reach_the_direct_and_script_tasks(self):
        self.run_environment("default")

    def test_explicit_cargo_home_credentials_reach_the_direct_and_script_tasks(self):
        self.run_environment("explicit")

    def test_activated_shell_credentials_reach_the_direct_and_script_tasks(self):
        self.run_environment("activated")

    def test_prepared_job_home_uses_its_own_source_and_no_credentials(self):
        # The Action's prepared job home names a different (public) mirror and
        # carries no credentials. It must win over the caller's corporate home,
        # which stays untouched and is never read.
        registry = self.start_registry(auth_required=False)
        dep = self.dep_project(registry["checksum"])
        self.prepare_project(fetch_manifest=dep / "Cargo.toml")
        managed = self.root / "osdk" / "data" / "cargo"
        mirror = f"sparse+https://127.0.0.1:{registry['port']}/index/"
        helper.merge_source_block(managed / "config.toml", mirror)
        helper.write_prepared_record(managed, mirror)
        original = self.root / "home" / ".cargo"
        self.write_corp(original, registry)
        credentials_before = _digest(original / "credentials.toml")
        env = self.environment(cargo_home=managed, extra=self.http_env(registry))
        for task in ("direct", "script"):
            completed = self.run_task(task, env)
            self.assertEqual(
                completed.returncode, 0, completed.stdout + completed.stderr
            )
            self.assertIn("reusing prepared source", completed.stderr)
        self.assertEqual(_digest(original / "credentials.toml"), credentials_before)
        self.assertFalse((managed / "credentials.toml").is_file())
        self.assertIn("osdk-selected", (managed / "config.toml").read_text())
        # The prepared mirror never sees the corporate token.
        self.assertTrue(registry["requests"])
        self.assertTrue(all(auth is None for _, auth in registry["requests"]))

    def test_the_osdk_shim_is_what_drops_the_credentials(self):
        # Red control: the shim replaces CARGO_HOME with the managed home, which
        # has the source but no token. The same fetch then fails with 401. If
        # this ever stops failing, the positive cases no longer prove the helper
        # bypasses the shim.
        registry = self.start_registry()
        dep = self.dep_project(registry["checksum"])
        self.prepare_project(fetch_manifest=dep / "Cargo.toml")
        self.write_corp(self.root / "home" / ".cargo", registry)
        managed = self.root / "osdk" / "data" / "cargo"
        managed.mkdir(parents=True, exist_ok=True)
        (managed / "config.toml").write_text(
            self.config_text(registry["port"]), encoding="utf-8"
        )
        env = self.environment(
            cargo_home=managed, extra=self.http_env(registry)
        )
        completed = subprocess.run(
            [
                str(self.root / "osdk" / "data" / "shims" / "cargo"),
                "fetch",
                "--locked",
                "--manifest-path",
                str(dep / "Cargo.toml"),
            ],
            cwd=str(self.project),
            env=env,
            capture_output=True,
            text=True,
            timeout=240,
        )
        self.assertNotEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertTrue(registry["requests"])
        # The shim's managed home carries the source but no token, so no request
        # of any kind is authenticated even though the caller's home has one.
        self.assertTrue(
            all(auth is None for _, auth in registry["requests"]),
            registry["requests"],
        )


def checkout_binary(name: str) -> Path | None:
    candidate = HERE.parent / "target" / "debug" / name
    return candidate if candidate.is_file() else None


def managed_rustup_home() -> Path | None:
    """The managed rustup the task environment exposes, read-only.

    Only the `toolchains` directory is needed; tests link it into a temporary
    data directory so no real SDK state is written.
    """
    data = os.environ.get("OSDK_DATA_DIR")
    if not data:
        return None
    rustup = Path(data) / "rustup"
    return rustup if (rustup / "toolchains").is_dir() else None


def repository_channel() -> str | None:
    path = HERE.parent / "rust-toolchain.toml"
    if not path.is_file():
        return None
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return None
    channel = data.get("toolchain", {}).get("channel")
    return channel if isinstance(channel, str) else None


def strict_windows_config_preflight(
    env: dict,
    *,
    host_os: str | None = None,
    resolved: str | None = None,
) -> str | None:
    """Return an actionable error unless the named write check is safe to run."""
    host_os = os.name if host_os is None else host_os
    if host_os != "nt":
        return (
            "cargo-source-windows-config requires Windows. Run `osdk run "
            "cargo-source-windows-config` inside a disposable native Windows "
            "CI runner or a throw-away Wine prefix."
        )
    if env.get("OSDK_CARGO_SOURCE_WINDOWS_WRITE") != "1":
        return (
            "the default-config write opt-in is missing. Invoke `osdk run "
            "cargo-source-windows-config`; the named task supplies the opt-in."
        )
    if env.get("OSDK_CONFIG_DIR"):
        return (
            "OSDK_CONFIG_DIR is set, so the Windows default directory is not "
            "under test. In a disposable runner or Wine profile, unset "
            "OSDK_CONFIG_DIR and run `osdk run cargo-source-windows-config`."
        )
    if resolved is None:
        resolved = helper._caller_osdk_config_dir(env)
    if not resolved:
        return (
            "the Windows Roaming AppData known folder could not be resolved; "
            "run the check in a disposable Windows runner or Wine profile with "
            "a working user profile."
        )
    allowed, reason = helper._windows_config_write_allowed(resolved, env)
    if not allowed:
        return (
            f"{reason}. Run the named task on a disposable GitHub Actions "
            "Windows runner, or in a throw-away WINEPREFIX that owns the "
            "resolved known folder."
        )
    return None


def strict_test_result_code(result: unittest.TestResult) -> int:
    """Treat a skipped or missing named check as a failed gate."""
    if result.testsRun == 0:
        print("the named Windows config check did not run", file=sys.stderr)
        return 1
    if result.skipped:
        reasons = "; ".join(reason for _, reason in result.skipped)
        print(
            "the named Windows config check was skipped: " + reasons,
            file=sys.stderr,
        )
        return 1
    return 0 if result.wasSuccessful() else 1


def run_strict_windows_config(
    env: dict | None = None,
    *,
    host_os: str | None = None,
    resolved: str | None = None,
) -> int:
    env = os.environ if env is None else env
    error = strict_windows_config_preflight(
        env, host_os=host_os, resolved=resolved
    )
    if error:
        print("cargo-source-windows-config: " + error, file=sys.stderr)
        return 2
    suite = unittest.defaultTestLoader.loadTestsFromName(
        STRICT_WINDOWS_CONFIG_TEST, module=sys.modules[__name__]
    )
    result = unittest.TextTestRunner().run(suite)
    return strict_test_result_code(result)


if __name__ == "__main__":
    if sys.argv[1:] == ["--strict-windows-config"]:
        sys.exit(run_strict_windows_config())
    # A renamed or accidentally ignored test class would make unittest exit 0
    # with "Ran 0 tests". The gate is this script's exit code, so treat an empty
    # run as a failure rather than a pass with nothing to show for it.
    program = unittest.main(exit=False)
    if program.result.testsRun == 0:
        print("no cargo-source tests ran", file=sys.stderr)
        sys.exit(1)
    sys.exit(0 if program.result.wasSuccessful() else 1)
