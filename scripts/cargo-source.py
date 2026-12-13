#!/usr/bin/env python3
"""Pick a reachable Cargo registry and apply it without touching daily config.

The repository used to pin a single mirror in `.cargo/config.toml`.  When that
mirror stalled every Cargo invocation failed, including the ones that only
needed a crate already present in the lockfile.  This helper asks the published
`osdk` CLI to rank its Cargo sources, reads the source it actually selected
from the generated lockfile, and then either

* `prepare` -- merges a source-replacement block into one or more job-specific
  `CARGO_HOME` directories (CI), so every later `cargo` and every Cargo
  subprocess started by a script sees the same selection; or
* `run` -- writes a throw-away config and starts Cargo with `--config`
  (local), leaving the user's `CARGO_HOME` and repository config untouched; or
* `merge-config` -- merges the selected block into a config a script copied
  into another home (the Wine test's isolated `CARGO_HOME`), replacing a block
  an earlier `prepare` wrote instead of appending a duplicate table.

Both modes share one selection function.  The helper never parses human-facing
output: the selected index comes from the schema-4 lockfile field that the CLI
itself consumes on replay.

`osdk`'s own source ranking is the only selection mechanism.  This script does
not re-implement speed tests or ordering, does not add a public CLI, and does
not invent a general Cargo-project adapter.  It is enabled explicitly by this
repository's tasks and workflows.

Native configuration always wins.  If the environment, a Cargo config file in
the current directory's ancestry, `CARGO_HOME`, or the Cargo home the caller had
before osdk redirected it already names a source, registry or credential, the
helper leaves it alone: injecting a public mirror over a private registry would
either break the build or send private names to the wrong place.  A managed task
environment replaces `CARGO_HOME` with osdk's own home, so the recorded original
(an explicit path or the platform default `~/.cargo`) is what the child Cargo
must read; the helper restores it instead of pointing Cargo at an empty home.
The managed task environment also puts the osdk shim first on `PATH`, and the
shim would put the managed `CARGO_HOME` back; the helper therefore starts the
toolchain's own Cargo and puts its `bin` first, so a script's nested Cargo
skips the shim too.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import posixpath
import re
import subprocess
import sys
import tempfile
import tomllib
import urllib.parse
from pathlib import Path

SCHEMA_VERSION = 4
PREFERRED_CRATE = "anstyle-parse"
OFFICIAL_INDEX = "sparse+https://index.crates.io/"
MARKER_BEGIN = "# osdk-selected-cargo-source begin"
MARKER_END = "# osdk-selected-cargo-source end"
SELECTED_SOURCE_ID = "osdk-selected"
# `prepare` records its result next to the config it may have written.  The
# official index writes no replacement block, so without this file a successful
# official selection is indistinguishable from "prepare never ran" and `run`
# would probe a second time.
PREPARED_RECORD = ".osdk-cargo-source.json"

# Cargo's own subcommands accept global options only before the subcommand.
# Everything else is an external subcommand (clippy, fmt, nextest, ...) that
# forwards trailing arguments to the inner Cargo invocation, so `--config`
# must follow it or the nested Cargo never sees the selected source.
BUILTIN_SUBCOMMANDS = {
    "add",
    "bench",
    "build",
    "check",
    "clean",
    "doc",
    "fetch",
    "fix",
    "generate-lockfile",
    "init",
    "install",
    "locate-project",
    "login",
    "logout",
    "metadata",
    "new",
    "owner",
    "package",
    "pkgid",
    "publish",
    "read-manifest",
    "remove",
    "report",
    "run",
    "rustc",
    "rustdoc",
    "search",
    "test",
    "tree",
    "uninstall",
    "update",
    "vendor",
    "verify-project",
    "version",
    "yank",
}

# External Cargo subcommands receive `--config` after their own name, because
# they forward trailing arguments to the Cargo invocation they start.  This is
# the set the repository's tasks use plus the common installed subcommands; an
# unknown first token is treated as a plain command instead (see `run`).
EXTERNAL_SUBCOMMANDS = {
    "audit",
    "bloat",
    "clippy",
    "deny",
    "expand",
    "fmt",
    "llvm-cov",
    "miri",
    "nextest",
    "tarpaulin",
    "udeps",
}

# Environment variables Cargo maps onto config keys.  Only keys that name a
# source, registry or credential count; a broad `CARGO_REGISTRIES_` prefix would
# treat `CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse` as a private registry and
# silently disable mirror selection for everybody who sets it.
SOURCE_ENV_SUFFIXES = ("_REPLACE_WITH",)
REGISTRY_ENV_SUFFIXES = ("_INDEX", "_TOKEN", "_CREDENTIAL_PROVIDER")
REGISTRY_ENV_KEYS = {
    "CARGO_REGISTRY_INDEX",
    "CARGO_REGISTRY_TOKEN",
    "CARGO_REGISTRY_CREDENTIAL_PROVIDER",
    "CARGO_REGISTRY_DEFAULT",
}


class SelectionError(RuntimeError):
    """The helper could not produce a trustworthy source selection."""


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def platform_key() -> str:
    system = platform.system()
    os_name = {"Linux": "linux", "Darwin": "macos", "Windows": "windows"}.get(system)
    if os_name is None:
        raise SelectionError(f"unsupported platform for Cargo lock keys: {system}")
    machine = platform.machine().lower()
    arch = {
        "x86_64": "x64",
        "amd64": "x64",
        "aarch64": "arm64",
        "arm64": "arm64",
        "i386": "x86",
        "i686": "x86",
        "armv7l": "arm",
        "armv6l": "arm",
    }.get(machine)
    if arch is None:
        raise SelectionError(f"unsupported architecture for Cargo lock keys: {machine}")
    libc = platform.libc_ver()[0].lower()
    if libc == "musl":
        return f"{os_name}-{arch}-musl"
    return f"{os_name}-{arch}"


def load_toml(path: Path) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


def read_rust_version(root: Path) -> str:
    toolchain = root / "rust-toolchain.toml"
    if toolchain.is_file():
        channel = load_toml(toolchain).get("toolchain", {}).get("channel")
        if isinstance(channel, str) and channel:
            return channel
    # Fall back to the project's declared tool when rust-toolchain.toml is
    # absent; the bootstrap project only needs *a* Rust identity, not the exact
    # toolchain, because the lock is not installed.
    config = root / "osdk.toml"
    if config.is_file():
        rust = load_toml(config).get("tools", {}).get("rust")
        if isinstance(rust, str) and rust:
            return rust
        if isinstance(rust, dict) and isinstance(rust.get("version"), str):
            return rust["version"]
    raise SelectionError(
        "cannot determine the Rust version for the bootstrap project: "
        f"no channel in {toolchain} and no [tools] rust in {config}"
    )


def pick_lock_crate(lock_path: Path) -> tuple[str, str]:
    """Return a (name, version) pair from Cargo.lock that can be locked.

    `anstyle-parse` is tiny, has no build script and is already in this
    repository's lockfile.  If it ever leaves, the first checksummed package in
    (name, version) order is equally fine: the bootstrap only needs one exact
    crates.io version to force source selection.
    """
    lock = load_toml(lock_path)
    packages = lock.get("package", [])
    if not isinstance(packages, list):
        raise SelectionError(f"{lock_path} has no [[package]] array")
    candidates = []
    for package in packages:
        name = package.get("name")
        version = package.get("version")
        checksum = package.get("checksum")
        if not (isinstance(name, str) and isinstance(version, str) and checksum):
            continue
        if not package.get("source", "").startswith("registry+"):
            continue
        candidates.append((name, version))
    for name, version in candidates:
        if name == PREFERRED_CRATE:
            return name, version
    if not candidates:
        raise SelectionError(
            f"{lock_path} contains no checksummed registry package to lock"
        )
    return sorted(candidates)[0]


def _is_credentialed(url: str) -> bool:
    parsed = urllib.parse.urlsplit(url[len("sparse+") :])
    if parsed.username or parsed.password:
        return True
    query = urllib.parse.parse_qs(parsed.query)
    return any(key.lower() in {"token", "access_token"} for key in query)


def validate_selected_source(source: str) -> str:
    if not source.startswith("sparse+https://"):
        raise SelectionError(
            f"selected Cargo source is not a sparse HTTPS index: {source}"
        )
    if _is_credentialed(source):
        raise SelectionError(
            "selected Cargo source embeds credentials; refusing to write it into "
            "a shared config"
        )
    return source


def parse_selected_source(
    lock_path: Path, crate: str, expected_platform: str
) -> str:
    lock = load_toml(lock_path)
    schema = lock.get("schema")
    if schema != SCHEMA_VERSION:
        raise SelectionError(
            f"{lock_path} has schema {schema!r}, expected {SCHEMA_VERSION}"
        )
    platforms = lock.get("platforms")
    if not isinstance(platforms, dict) or not platforms:
        raise SelectionError(f"{lock_path} has no [platforms] entries")
    if expected_platform in platforms:
        entry = platforms[expected_platform]
    elif len(platforms) == 1:
        entry = next(iter(platforms.values()))
    else:
        # More than one platform and none matches: find the single platform that
        # carries the requested tool.  Ambiguity is an error, not a guess.
        matches = [
            value
            for value in platforms.values()
            if isinstance(value, dict)
            and isinstance(value.get("tools"), dict)
            and f"cargo:{crate}" in value["tools"]
        ]
        if len(matches) != 1:
            raise SelectionError(
                f"{lock_path} has no unambiguous platform entry for "
                f"{expected_platform} / cargo:{crate}"
            )
        entry = matches[0]
    tools = entry.get("tools") if isinstance(entry, dict) else None
    if not isinstance(tools, dict):
        raise SelectionError(f"{lock_path} platform entry has no [tools] table")
    tool = tools.get(f"cargo:{crate}")
    if not isinstance(tool, dict):
        raise SelectionError(
            f"{lock_path} does not record cargo:{crate}; the bootstrap lock is incomplete"
        )
    native = tool.get("native")
    if not isinstance(native, dict):
        raise SelectionError(
            f"{lock_path} cargo:{crate} has no [native] metadata; "
            "the published CLI may be older than the lock schema this helper reads"
        )
    source = native.get("source")
    if not isinstance(source, str) or not source:
        raise SelectionError(
            f"{lock_path} cargo:{crate}.native has no source; cannot tell which "
            "index the CLI selected"
        )
    return validate_selected_source(source)


def _strip_generated_block(text: str) -> str:
    pattern = re.compile(
        re.escape(MARKER_BEGIN) + r".*?" + re.escape(MARKER_END) + r"\n?",
        re.DOTALL,
    )
    return pattern.sub("", text)


def _config_names_source(value: object) -> bool:
    if not isinstance(value, dict):
        return True
    source_keys = {"replace-with", "registry", "directory", "local-registry", "git"}
    return bool(source_keys.intersection(value))


def _toml_names_native_source(text: str) -> bool:
    try:
        config = tomllib.loads(_strip_generated_block(text))
    except tomllib.TOMLDecodeError:
        # A malformed config is still the user's configuration.  Refusing to
        # overwrite it is safer than silently replacing the source it might
        # have named.
        return True
    source = config.get("source")
    if isinstance(source, dict) and any(
        _config_names_source(value) for value in source.values()
    ):
        return True
    registries = config.get("registries")
    if isinstance(registries, dict) and registries:
        return True
    registry = config.get("registry")
    if isinstance(registry, dict) and registry:
        return True
    return False


def _environment_names_native_source(env: dict) -> list[str]:
    reasons = []
    for key, value in env.items():
        if not value:
            continue
        if key.startswith("CARGO_SOURCE_") and key.endswith(SOURCE_ENV_SUFFIXES):
            reasons.append(key)
        elif key.startswith("CARGO_REGISTRIES_") and key.endswith(
            REGISTRY_ENV_SUFFIXES
        ):
            reasons.append(key)
        elif key in REGISTRY_ENV_KEYS:
            reasons.append(key)
    return reasons


def _default_cargo_homes(env: dict) -> list[Path]:
    """Where Cargo looks for its config when `CARGO_HOME` is not set."""
    homes = []
    for key in ("HOME", "USERPROFILE"):
        value = env.get(key)
        if value:
            homes.append(Path(value) / ".cargo")
    return homes


def _caller_cargo_roots(env: dict) -> list[Path]:
    """The Cargo home(s) holding the caller's own configuration.

    A managed task environment points `CARGO_HOME` at osdk's home and records
    the caller's value in `OSDK_ORIG_CARGO_HOME_{PRESENT,SET}`. When that
    bookkeeping is present the original wins: an explicit path, or the platform
    default when the caller had none. Without it the current `CARGO_HOME` is the
    caller's own, or the platform default when it is unset. The managed home is
    never inspected on the caller's behalf: its contents are osdk's, not the
    user's.
    """
    if env.get("OSDK_ORIG_CARGO_HOME_SET"):
        recorded = env.get("OSDK_ORIG_CARGO_HOME")
        if recorded:
            return [Path(recorded)]
        return _default_cargo_homes(env)
    value = env.get("CARGO_HOME")
    if value:
        return [Path(value)]
    return _default_cargo_homes(env)


def _candidate_config_roots(cwd: Path, env: dict) -> list[Path]:
    roots = []
    for ancestor in [cwd, *cwd.parents]:
        roots.append(ancestor / ".cargo")
    roots.extend(_caller_cargo_roots(env))
    return roots


def _candidate_config_files(cwd: Path, env: dict) -> list[Path]:
    files = []
    for root in _candidate_config_roots(cwd, env):
        files.append(root / "config.toml")
        files.append(root / "config")
        files.append(root / "credentials.toml")
        files.append(root / "credentials")
    return files


def _restore_caller_cargo_home(env: dict) -> dict:
    """Undo osdk's `CARGO_HOME` redirection for a child that must read native
    configuration.

    The managed task environment set `CARGO_HOME` to osdk's home. A source or
    credential in the caller's own home is only read through `CARGO_HOME` (or
    the platform default), so keeping the managed value would make it invisible.
    Put the caller's value back: an explicit path, or no `CARGO_HOME` at all so
    Cargo falls back to `~/.cargo`. Cargo and every script sub-Cargo inherit it.
    """
    if not env.get("OSDK_ORIG_CARGO_HOME_SET"):
        return env
    child = dict(env)
    recorded = child.get("OSDK_ORIG_CARGO_HOME")
    if child.get("OSDK_ORIG_CARGO_HOME_PRESENT") == "1" and recorded:
        child["CARGO_HOME"] = recorded
    else:
        child.pop("CARGO_HOME", None)
    return child


def native_configuration_reasons(
    cwd: Path, env: dict, extra_argv: list[str] | None = None
) -> list[str]:
    reasons = _environment_names_native_source(env)
    for path in _candidate_config_files(cwd, env):
        if not path.is_file():
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except OSError as error:
            reasons.append(f"{path}: {error}")
            continue
        if path.name.startswith("credential"):
            # Credentials alone do not choose an index, but a registries section
            # means a private registry is in play; keep it untouched.
            if "[registries." in text or "[registry]" in text:
                reasons.append(str(path))
            continue
        if _toml_names_native_source(text):
            reasons.append(str(path))
    if extra_argv:
        for token in extra_argv:
            if token in {"--config", "--registry", "--index"} or token.startswith(
                ("--config=", "--registry=", "--index=")
            ):
                reasons.append(f"cargo argument {token}")
    return reasons


def _home_directory(env: dict) -> str | None:
    """The user's home directory as the platform resolves it.

    `directories` reads `HOME` and, on Unix, falls back to the password
    database when it is unset or empty.  Reading only the environment would
    drop a contributor's `~/.config/osdk` whenever a tool cleared `HOME`.
    """
    home = env.get("HOME") or env.get("USERPROFILE")
    if home:
        return home
    if os.name == "nt":
        return None
    try:
        import pwd
    except ImportError:
        return None
    try:
        return pwd.getpwuid(os.getuid()).pw_dir
    except (KeyError, OSError):
        return None


def _windows_roaming_appdata() -> str | None:
    """The Roaming AppData directory the Windows shell reports.

    `directories` (used by osdk) asks Windows for the known folder, and that
    answer ignores the `APPDATA` environment variable.  A managed or activated
    environment can rewrite or clear `APPDATA`, so reading the variable would
    point the bootstrap CLI at a directory the caller's own CLI never uses.
    Only a real Windows host can answer; elsewhere this returns `None` and the
    caller falls back to `APPDATA` for testability.
    """
    if os.name != "nt":
        return None
    try:
        import ctypes
        import uuid
    except ImportError:
        return None
    try:
        shell32 = ctypes.windll.shell32
        ole32 = ctypes.windll.ole32
    except AttributeError:
        return None
    # FOLDERID_RoamingAppData = {3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}
    folder_id = uuid.UUID("3eb685db-65f9-4cf6-a03a-e3ef65729f3d").bytes_le
    identifier = (ctypes.c_ubyte * 16).from_buffer_copy(folder_id)
    path = ctypes.c_wchar_p()
    result = shell32.SHGetKnownFolderPath(
        ctypes.byref(identifier), 0, None, ctypes.byref(path)
    )
    if result != 0 or not path.value:
        return None
    try:
        return path.value
    finally:
        ole32.CoTaskMemFree(path)


def _caller_osdk_config_dir(env: dict, system: str | None = None) -> str | None:
    """The osdk configuration directory the caller's own CLI resolves.

    `osdk source pin` writes to this directory.  It is `OSDK_CONFIG_DIR` when
    set, otherwise the platform default that `directories::ProjectDirs` produces
    for the `osdk` application.  Resolving it here, before the bootstrap
    environment replaces `HOME`/`XDG_CONFIG_HOME`, lets a source pinned without
    an explicit `OSDK_CONFIG_DIR` reach the bootstrap CLI.
    """
    explicit = env.get("OSDK_CONFIG_DIR")
    if explicit:
        return explicit
    system = system or platform.system()
    if system == "Windows":
        # `directories` resolves the Roaming AppData known folder, not the
        # `APPDATA` variable.  A rewritten or cleared variable must not move
        # the bootstrap CLI to a directory the caller's CLI never reads.
        appdata = _windows_roaming_appdata() or env.get("APPDATA")
        return str(Path(appdata) / "osdk" / "config") if appdata else None
    home = _home_directory(env)
    if system == "Darwin":
        return str(Path(home) / "Library" / "Application Support" / "osdk") if home else None
    # Linux and other unixes follow the XDG base directory specification.
    xdg = env.get("XDG_CONFIG_HOME")
    if xdg and Path(xdg).is_absolute():
        return str(Path(xdg) / "osdk")
    return str(Path(home) / ".config" / "osdk") if home else None


_WINDOWS_DRIVE_PATH = re.compile(r"^([A-Za-z]):[\\/](.*)$")


def _wine_path_under_prefix(resolved: str, prefix: str) -> str | None:
    """Map a Windows path into the host path of a Wine prefix.

    `C:` is the prefix's own drive, so it maps under `<prefix>/drive_c`.  `Z:`
    is the host root Wine exposes.  Other letters come from `dosdevices`
    mappings this helper cannot resolve, so the caller treats them as outside
    the prefix.
    """
    match = _WINDOWS_DRIVE_PATH.match(resolved)
    if not match:
        return None
    drive, rest = match.group(1).lower(), match.group(2).replace("\\", "/")
    # The Windows path came from the guest, while WINEPREFIX is a Unix host
    # path.  Keep those grammars separate: repeated separators and traversal
    # components are not needed for a known-folder result and make the host
    # mapping ambiguous.
    if rest.startswith("/") or "//" in rest or ".." in rest.split("/"):
        return None
    if drive == "c":
        return posixpath.join(prefix, "drive_c", rest)
    if drive == "z":
        return posixpath.join("/", rest)
    return None


def _windows_config_write_allowed(resolved: str, env: dict) -> tuple[bool, str]:
    """Whether writing the default Windows config targets a disposable profile.

    The write only makes sense in a throw-away identity.  Under Wine the
    resolved path is a Windows path while `WINEPREFIX` is a host path, so the
    drive is mapped into the prefix before checking containment.  A native CI
    runner has no prefix and is disposable by construction.  Anything else is
    refused, so an ordinary checkout never rewrites the daily config.
    """
    prefix = env.get("WINEPREFIX")
    if prefix:
        mapped = _wine_path_under_prefix(resolved, prefix)
        if mapped is not None:
            mapped_text = posixpath.normpath(mapped)
            prefix_text = posixpath.normpath(prefix)
            if mapped_text == prefix_text or mapped_text.startswith(
                prefix_text + "/"
            ):
                return True, ""
        return False, f"the resolved config {resolved} is outside WINEPREFIX {prefix}"
    if env.get("GITHUB_ACTIONS") == "true" and env.get("RUNNER_TEMP"):
        return True, ""
    return (
        False,
        "no disposable identity: set WINEPREFIX to a prefix that owns the "
        "config, or run on a CI runner with RUNNER_TEMP",
    )


def _is_osdk_shim(path: Path) -> bool:
    """Whether `path` is the osdk launcher standing in for a tool.

    Unix shims are symlinks to `osdk-shim`; the launcher itself may also be
    invoked by name. A real Cargo never resolves to either.
    """
    return path.resolve().name.lower() in {"osdk-shim", "osdk-shim.exe"}


def _real_cargo_on_path(env: dict, windows: bool | None = None) -> str | None:
    """The first Cargo on `PATH` that is not the osdk shim.

    The shim rewrites `CARGO_HOME` to osdk's managed directory before running
    the real Cargo, so a source or credential in the caller's home never reaches
    it. Native execution therefore starts the toolchain's own Cargo, and puts its
    `bin` first so Cargo subprocesses a script starts take the same path.

    On Windows the shim is an extension-less copy next to a `.cmd` wrapper, while
    a real Cargo is always `cargo.exe`; looking for the `.exe` skips the copy.
    """
    windows = os.name == "nt" if windows is None else windows
    names = ("cargo.exe",) if windows else ("cargo",)
    for directory in env.get("PATH", "").split(os.pathsep):
        if not directory:
            continue
        for name in names:
            candidate = Path(directory) / name
            if candidate.is_file() and not _is_osdk_shim(candidate):
                return str(candidate)
    return None


def _prepend_cargo_bin(env: dict, cargo: str) -> dict:
    """Put the chosen Cargo's directory before the rest of `PATH`."""
    directory = Path(cargo).parent
    if not directory.is_dir():
        return env
    child = dict(env)
    parts = [str(directory)]
    parts.extend(part for part in child.get("PATH", "").split(os.pathsep) if part)
    child["PATH"] = os.pathsep.join(parts)
    return child


def _cargo_for_rust_toolchain(toolchain: str, env: dict) -> str:
    """Resolve Cargo from one rustup toolchain instead of trusting `PATH`.

    `rustup run TOOLCHAIN python ...` selects the outer Python process. A Cargo
    that Python starts later is still resolved from `PATH`, where the repository
    toolchain can precede TOOLCHAIN. Ask rustup for the concrete Cargo path; the
    normal dispatch path will also put its sibling rustc first.
    """
    command = ["rustup", "which", "--toolchain", toolchain, "cargo"]
    try:
        completed = subprocess.run(
            command,
            env=env,
            stdin=None,
            capture_output=True,
            text=True,
        )
    except FileNotFoundError as error:
        raise SelectionError(
            "cannot run rustup to resolve the requested Cargo"
        ) from error
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip()
        suffix = f": {detail}" if detail else ""
        raise SelectionError(
            f"rustup could not resolve Cargo for toolchain {toolchain}"
            f" (exit {completed.returncode}){suffix}"
        )
    lines = [line.strip() for line in completed.stdout.splitlines() if line.strip()]
    if len(lines) != 1:
        raise SelectionError(
            f"rustup returned no unambiguous Cargo path for toolchain {toolchain}"
        )
    cargo = Path(lines[0])
    if not cargo.is_file():
        raise SelectionError(
            f"rustup returned a missing Cargo for toolchain {toolchain}: {cargo}"
        )
    return str(cargo)


def _bootstrap_env(root: Path, user_config: bool) -> dict:
    """Environment for the bootstrap CLI.

    All manager state lives under `root`, so the selection cannot read or write
    the caller's SDK directories.  Local runs point `OSDK_CONFIG_DIR` at the
    caller's effective configuration directory, so a source pinned there still
    wins; CI runs start from an empty config because a runner's SDK state is not
    part of the job.
    """
    env = {
        "PATH": os.environ.get("PATH", ""),
        "HOME": str(root / "home"),
        "TMPDIR": str(root / "tmp"),
        "LANG": os.environ.get("LANG", "C.UTF-8"),
        "LC_ALL": os.environ.get("LC_ALL", "C.UTF-8"),
        "OSDK_DATA_DIR": str(root / "osdk" / "data"),
        "OSDK_CACHE_DIR": str(root / "osdk" / "cache"),
        "OSDK_CONFIG_DIR": str(root / "osdk" / "config"),
        "OSDK_STORE_DIR": str(root / "osdk" / "store"),
        "OSDK_INSTALL_DIR": str(root / "osdk" / "installs"),
        "CARGO_HOME": str(root / "cargo"),
        "RUSTUP_HOME": str(root / "rustup"),
        "XDG_CACHE_HOME": str(root / "xdg-cache"),
        "XDG_CONFIG_HOME": str(root / "xdg-config"),
        "XDG_DATA_HOME": str(root / "xdg-data"),
    }
    # Windows networking and child processes need the OS installation
    # paths even though the SDK and the user profile are deliberately isolated.
    if os.name == "nt":
        for key in ("SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT"):
            if key in os.environ:
                env[key] = os.environ[key]
        env.update(USERPROFILE=env["HOME"], TEMP=env["TMPDIR"], TMP=env["TMPDIR"])
    if user_config:
        inherited = _caller_osdk_config_dir(os.environ)
        if inherited:
            env["OSDK_CONFIG_DIR"] = inherited
    # Corporate proxies and custom CA bundles are part of reaching a mirror,
    # not of choosing one; pass them through.  Do not pass OSDK_OFFLINE or
    # OSDK_SOURCE_MODE: the selection must run live with its default ranking.
    for key in (
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ):
        if key in os.environ:
            env[key] = os.environ[key]
    return env


def select_source(
    osdk: str,
    root: Path,
    *,
    user_config: bool,
    timeout: float = 180.0,
) -> tuple[str, str, str]:
    """Run the bootstrap CLI and return (crate, version, sparse index)."""
    crate, version = pick_lock_crate(root / "Cargo.lock")
    rust_version = read_rust_version(root)
    with tempfile.TemporaryDirectory(prefix="osdk-cargo-source.") as temporary:
        work = Path(temporary)
        project = work / "project"
        project.mkdir()
        (project / "osdk.toml").write_text(
            f'[tools]\nrust = "{rust_version}"\n', encoding="utf-8"
        )
        env = _bootstrap_env(work, user_config)
        for directory in (
            "home",
            "tmp",
            "cargo",
            "rustup",
            "xdg-cache",
            "xdg-config",
            "xdg-data",
        ):
            (work / directory).mkdir(parents=True, exist_ok=True)
        command = [
            osdk,
            "--yes",
            "--refresh-sources",
            "lock",
            f"cargo:{crate}@{version}",
        ]
        try:
            completed = subprocess.run(
                command,
                cwd=project,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=timeout,
            )
        except FileNotFoundError as error:
            raise SelectionError(f"cannot run {osdk}: {error}") from error
        except subprocess.TimeoutExpired as error:
            raise SelectionError(
                f"osdk source selection timed out after {timeout:g}s"
            ) from error
        if completed.returncode != 0:
            raise SelectionError(
                "osdk could not select a Cargo source "
                f"(exit {completed.returncode})\n"
                f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
            )
        lock_path = project / "osdk.lock"
        if not lock_path.is_file():
            raise SelectionError(
                "osdk reported success but wrote no osdk.lock; cannot read the "
                "selected source"
            )
        source = parse_selected_source(lock_path, crate, platform_key())
    return crate, version, source


def render_block(index: str) -> str:
    return (
        f"{MARKER_BEGIN}\n"
        "[source.crates-io]\n"
        f'replace-with = "{SELECTED_SOURCE_ID}"\n'
        "\n"
        f"[source.{SELECTED_SOURCE_ID}]\n"
        f'registry = "{index}"\n'
        f"{MARKER_END}\n"
    )


def merge_source_block(path: Path, index: str) -> None:
    """Merge the source block into `path`, preserving every other section.

    The generated block is delimited so a later run can replace exactly its own
    text.  User sections (`[net]`, `[resolver]`, `[target.*]`, `[alias]`, ...)
    are copied through byte for byte.
    """
    path.parent.mkdir(parents=True, exist_ok=True)
    existing = path.read_text(encoding="utf-8") if path.is_file() else ""
    stripped = _strip_generated_block(existing).rstrip()
    if index == OFFICIAL_INDEX:
        if stripped:
            path.write_text(stripped + "\n", encoding="utf-8")
        elif path.exists():
            path.unlink()
        return
    block = render_block(index)
    body = f"{stripped}\n\n{block}" if stripped else block
    path.write_text(body, encoding="utf-8")


def index_from_config(path: Path) -> str:
    """Read the selected index out of a config written by `run` or `prepare`.

    The block is delimited by the same markers `merge_source_block` uses, so
    only this helper's own text is parsed; a user's `[source.crates-io]` is
    never mistaken for a selection.
    """
    text = path.read_text(encoding="utf-8")
    match = re.search(
        re.escape(MARKER_BEGIN) + r"(.*?)" + re.escape(MARKER_END),
        text,
        re.DOTALL,
    )
    if not match:
        raise SelectionError(f"{path} has no generated source block")
    try:
        block = tomllib.loads(match.group(1))
    except tomllib.TOMLDecodeError as error:
        raise SelectionError(f"{path} generated block is not valid TOML: {error}")
    source = block.get("source")
    selected = source.get(SELECTED_SOURCE_ID) if isinstance(source, dict) else None
    index = selected.get("registry") if isinstance(selected, dict) else None
    if not isinstance(index, str):
        raise SelectionError(f"{path} generated block names no registry")
    return validate_selected_source(index)


def command_merge_config(args: argparse.Namespace) -> int:
    """Merge a selected source block into an existing Cargo config.

    A caller that copies a prepared config into another home (the Wine test's
    isolated `CARGO_HOME`) must replace the generated block, not append a
    second copy: two `[source.crates-io]` tables make Cargo reject the file
    with a duplicate-key error before it runs anything.
    """
    try:
        index = index_from_config(Path(args.source))
    except OSError as error:
        print(f"cargo-source: {error}", file=sys.stderr)
        return 1
    merge_source_block(Path(args.target), index)
    return 0


def default_prepare_targets(env: dict) -> list[Path]:
    targets = []
    cargo_home = env.get("CARGO_HOME")
    if cargo_home:
        targets.append(Path(cargo_home))
    data_dir = env.get("OSDK_DATA_DIR")
    if data_dir:
        targets.append(Path(data_dir) / "cargo")
    cache_dir = env.get("OSDK_CACHE_DIR")
    if cache_dir:
        targets.append(Path(cache_dir) / "pkg" / "cargo")
    unique = []
    seen = set()
    for target in targets:
        resolved = str(target.resolve())
        if resolved in seen:
            continue
        seen.add(resolved)
        unique.append(target)
    return unique


def read_prepared_source(env: dict) -> str | None:
    """Return the index selected by an earlier `prepare`, if there is one.

    In CI, `prepare` runs once before the first download. A task that is itself
    wrapped by `run` must reuse that selection instead of probing again: the
    point of preparing once is that every later Cargo invocation in the job
    shares one source.

    The result is recorded separately from the config block because the official
    index writes no replacement. The block is still read for a `CARGO_HOME`
    prepared by an older helper; it is recognised by its delimiters, so a user's
    own source configuration is never mistaken for it.
    """
    pattern = re.compile(
        re.escape(MARKER_BEGIN) + r"(.*?)" + re.escape(MARKER_END),
        re.DOTALL,
    )
    for target in default_prepare_targets(env):
        record = target / PREPARED_RECORD
        if record.is_file():
            try:
                data = json.loads(record.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                data = None
            index = data.get("index") if isinstance(data, dict) else None
            if isinstance(index, str):
                try:
                    return validate_selected_source(index)
                except SelectionError:
                    pass
        config = target / "config.toml"
        if not config.is_file():
            continue
        try:
            text = config.read_text(encoding="utf-8")
        except OSError:
            continue
        match = pattern.search(text)
        if not match:
            continue
        try:
            block = tomllib.loads(match.group(1))
        except tomllib.TOMLDecodeError:
            continue
        source = (
            block.get("source", {}).get(SELECTED_SOURCE_ID, {}).get("registry")
            if isinstance(block.get("source"), dict)
            else None
        )
        if not isinstance(source, str):
            continue
        try:
            return validate_selected_source(source)
        except SelectionError:
            continue
    return None


def write_prepared_record(target: Path, index: str) -> None:
    """Record which source `prepare` selected, including the official index."""
    target.mkdir(parents=True, exist_ok=True)
    (target / PREPARED_RECORD).write_text(
        json.dumps({"index": index}) + "\n", encoding="utf-8"
    )


def _insert_config_argument(argv: list[str], config_path: Path) -> list[str]:
    if not argv:
        return argv
    if argv[0].startswith("-"):
        return ["--config", str(config_path), *argv]
    if argv[0] in BUILTIN_SUBCOMMANDS:
        return ["--config", str(config_path), *argv]
    # External subcommand: global options are not accepted here, but the
    # subcommand forwards trailing arguments to the Cargo invocation it starts.
    return [argv[0], "--config", str(config_path), *argv[1:]]


def run_command(
    cargo: str, argv: list[str], env: dict, config_path: Path | None
) -> int:
    if config_path is None:
        command = [cargo, *argv]
    else:
        command = [cargo, *_insert_config_argument(argv, config_path)]
    try:
        completed = subprocess.run(command, env=env, stdin=None)
    except FileNotFoundError:
        print(f"cargo-source: cannot run {cargo}", file=sys.stderr)
        return 127
    return completed.returncode


def command_select(args: argparse.Namespace) -> int:
    root = args.project_root.resolve()
    crate, version, source = select_source(
        args.osdk, root, user_config=False, timeout=args.timeout
    )
    print(f"{crate}@{version} {source}")
    return 0


def command_prepare(args: argparse.Namespace) -> int:
    root = args.project_root.resolve()
    env = dict(os.environ)
    cwd = Path.cwd()
    reasons = native_configuration_reasons(cwd, env)
    if reasons:
        print(
            "cargo-source: keeping native Cargo configuration ("
            + ", ".join(reasons)
            + ")",
            file=sys.stderr,
        )
        return 0
    targets = [Path(value) for value in args.cargo_home] or default_prepare_targets(
        env
    )
    if not targets:
        print(
            "cargo-source: no CARGO_HOME to prepare; pass --cargo-home",
            file=sys.stderr,
        )
        return 2
    try:
        crate, version, source = select_source(
            args.osdk, root, user_config=False, timeout=args.timeout
        )
    except SelectionError as error:
        print(f"cargo-source: {error}", file=sys.stderr)
        return 1
    print(f"cargo-source: {crate}@{version} -> {source}", file=sys.stderr)
    for target in targets:
        config = target / "config.toml"
        merge_source_block(config, source)
        write_prepared_record(target, source)
        print(f"cargo-source: wrote {config}", file=sys.stderr)
    return 0


def _is_cargo_invocation(argv: list[str], explicit_cargo: bool) -> bool:
    if explicit_cargo:
        return True
    if not argv:
        return False
    first = argv[0]
    return first in BUILTIN_SUBCOMMANDS or first in EXTERNAL_SUBCOMMANDS


def _run_plain(argv: list[str], env: dict) -> int:
    try:
        completed = subprocess.run(argv, env=env, stdin=None)
    except FileNotFoundError:
        print(f"cargo-source: cannot run {argv[0]}", file=sys.stderr)
        return 127
    return completed.returncode


def command_run(args: argparse.Namespace) -> int:
    root = args.project_root.resolve()
    argv = list(args.command)
    if argv and argv[0] == "--":
        argv = argv[1:]
    if not argv:
        print("cargo-source: no command given", file=sys.stderr)
        return 2
    # Accept both `run -- build` and the natural `run -- cargo build`; the
    # executable is chosen separately so a path with spaces stays one argument.
    env = dict(os.environ)
    explicit_cargo = args.cargo
    rust_toolchain = getattr(args, "rust_toolchain", "")
    if rust_toolchain:
        try:
            explicit_cargo = _cargo_for_rust_toolchain(rust_toolchain, env)
        except SelectionError as error:
            print(f"cargo-source: {error}", file=sys.stderr)
            return 1
        print(
            f"cargo-source: rustup toolchain {rust_toolchain} -> {explicit_cargo}",
            file=sys.stderr,
        )
    cargo_is_explicit = bool(explicit_cargo)
    if argv and Path(argv[0]).name in {"cargo", "cargo.exe"}:
        argv = argv[1:]
        cargo_is_explicit = True
    cargo_mode = _is_cargo_invocation(argv, cargo_is_explicit)
    reasons = native_configuration_reasons(Path.cwd(), env, extra_argv=argv)
    if reasons:
        print(
            "cargo-source: keeping native Cargo configuration ("
            + ", ".join(reasons)
            + ")",
            file=sys.stderr,
        )
        native_env = _restore_caller_cargo_home(env)
        if native_env.get("CARGO_HOME") != env.get("CARGO_HOME"):
            print(
                "cargo-source: child Cargo reads CARGO_HOME="
                + (native_env.get("CARGO_HOME") or "<unset: platform default>"),
                file=sys.stderr,
            )
        return _dispatch(explicit_cargo, argv, native_env, None, cargo_mode)
    prepared = read_prepared_source(env)
    if prepared is not None:
        source = prepared
        print(
            f"cargo-source: reusing prepared source {source}",
            file=sys.stderr,
        )
    else:
        try:
            _crate, _version, source = select_source(
                args.osdk, root, user_config=True, timeout=args.timeout
            )
        except SelectionError as error:
            print(f"cargo-source: {error}", file=sys.stderr)
            return 1
        print(
            f"cargo-source: {_crate}@{_version} -> {source}",
            file=sys.stderr,
        )
    if source == OFFICIAL_INDEX:
        print(
            "cargo-source: osdk selected the official crates.io index; "
            "no source replacement needed",
            file=sys.stderr,
        )
        return _dispatch(explicit_cargo, argv, env, None, cargo_mode)
    with tempfile.TemporaryDirectory(prefix="osdk-cargo-config.") as temporary:
        config = Path(temporary) / "config.toml"
        config.write_text(render_block(source), encoding="utf-8")
        env["OSDK_CARGO_SOURCE_CONFIG"] = str(config)
        # Scripts that copy the config into another home need the same Python
        # that is running this helper, which may not be `python3` on PATH.
        env["OSDK_CARGO_SOURCE_PYTHON"] = sys.executable
        return _dispatch(explicit_cargo, argv, env, config, cargo_mode)


def _dispatch(
    explicit_cargo: str | None,
    argv: list[str],
    env: dict,
    config: Path | None,
    cargo_mode: bool,
) -> int:
    """Start the command with a real Cargo in front of the osdk shim.

    The managed task environment puts the shim first on `PATH`. The shim
    replaces `CARGO_HOME` with osdk's directory, so a native source, registry or
    credential the helper just restored would still be invisible. Choose the
    toolchain's own Cargo and put its `bin` first, so both the direct invocation
    and any Cargo a script starts skip the shim.
    """
    cargo = explicit_cargo or _real_cargo_on_path(env)
    if cargo_mode and not cargo:
        print("cargo-source: cargo is not on PATH", file=sys.stderr)
        return 127
    if cargo:
        env = _prepend_cargo_bin(env, cargo)
    return _run_cargo_or_plain(cargo, argv, env, config, cargo_mode)


def _run_cargo_or_plain(
    cargo: str | None,
    argv: list[str],
    env: dict,
    config: Path | None,
    cargo_mode: bool,
) -> int:
    if cargo_mode:
        assert cargo is not None
        return run_command(cargo, argv, env, config)
    return _run_plain(argv, env)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Select a reachable Cargo registry with the published osdk CLI and "
            "apply it without modifying the user's Cargo configuration."
        )
    )
    parser.add_argument(
        "--osdk", default="osdk", help="osdk CLI used to rank Cargo sources"
    )
    parser.add_argument(
        "--project-root",
        type=Path,
        default=repo_root(),
        help="repository root holding Cargo.lock and rust-toolchain.toml",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=180.0,
        help="seconds allowed for source selection",
    )
    subparsers = parser.add_subparsers(dest="mode", required=True)

    select_parser = subparsers.add_parser(
        "select", help="print the crate, version and selected sparse index"
    )
    select_parser.set_defaults(handler=command_select)

    prepare_parser = subparsers.add_parser(
        "prepare",
        help="merge source replacement into job-specific CARGO_HOME directories",
    )
    prepare_parser.add_argument(
        "--cargo-home",
        action="append",
        default=[],
        help=(
            "CARGO_HOME to prepare (repeatable); defaults to CARGO_HOME, "
            "$OSDK_DATA_DIR/cargo and $OSDK_CACHE_DIR/pkg/cargo"
        ),
    )
    prepare_parser.set_defaults(handler=command_prepare)

    run_parser = subparsers.add_parser(
        "run",
        help="run cargo with a temporary --config that selects the source",
    )
    cargo_choice = run_parser.add_mutually_exclusive_group()
    cargo_choice.add_argument(
        "--cargo", default="", help="cargo executable (defaults to PATH)"
    )
    cargo_choice.add_argument(
        "--rust-toolchain",
        default="",
        help=(
            "rustup toolchain whose concrete Cargo and sibling rustc must run; "
            "resolved with `rustup which --toolchain TOOLCHAIN cargo`"
        ),
    )
    run_parser.add_argument(
        "command",
        nargs=argparse.REMAINDER,
        help="cargo subcommand and arguments, without a leading `cargo`",
    )
    run_parser.set_defaults(handler=command_run)

    merge_parser = subparsers.add_parser(
        "merge-config",
        help="merge a selected source block into an existing Cargo config",
    )
    merge_parser.add_argument(
        "--target", required=True, help="Cargo config file to update"
    )
    merge_parser.add_argument(
        "--source",
        required=True,
        help="config file holding the block to merge (written by run or prepare)",
    )
    merge_parser.set_defaults(handler=command_merge_config)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.mode == "run" and args.command and args.command[0] == "--":
        args.command = args.command[1:]
    try:
        return args.handler(args)
    except SelectionError as error:
        print(f"cargo-source: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
