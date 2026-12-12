#!/usr/bin/env python3
"""Real, bounded npm/pnpm/uv smoke. State and native caches are temp-isolated.

Usage: python3 scripts/test-deps-monorepo.py [--bin target/debug/osdk]
Optional --state-prefix points at a previously created, isolated test state.
Every child runs with an environment built from a whitelist: the caller's
index, proxy, toolchain and cache settings are not inherited, and each
ecosystem's state and cache directory is redirected under the run's temporary
directory. The receipts mask credentials found inside URLs.
`--self-test` proves the recorder and the inventory comparison go red on
known-bad samples, then exits without running a scenario.
Uses only small packages; never downloads models. This is an opt-in live check.
"""
import argparse
import base64
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import traceback
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote_plus

parser = argparse.ArgumentParser()
parser.add_argument('--bin', default='target/debug/osdk')
parser.add_argument('--state-prefix')
# When set, every subprocess is written to its own directory with the exact
# argv, cwd, explicit environment, real return code, elapsed/timed-out flag and
# *separate* stdout/stderr. The top-level harness only sees this script's exit
# code; that cannot tell a real command failure from an assertion, so the
# per-command record is what an acceptance check reads.
parser.add_argument('--record-dir',
                    help='keep the per-command receipts here (default: a temporary directory)')
parser.add_argument('--self-test', action='store_true',
                    help='prove the recorder and inventory comparison go red, then exit')
args = parser.parse_args()
binary = Path(args.bin).resolve()

# Every location a child could otherwise read from the caller's machine:
# the home directory, osdk's own state, the XDG lookup paths, the temp
# directory and the state and cache of each ecosystem the scenarios drive.
# Each is redirected to a directory under the run's `base`.
ISOLATED_DIRS = (('HOME', 'home'), ('USERPROFILE', 'home'),
                 ('OSDK_CONFIG_DIR', 'config'),
                 ('OSDK_DATA_DIR', 'data'), ('OSDK_CACHE_DIR', 'cache'),
                 ('OSDK_INSTALL_DIR', 'installs'), ('OSDK_STORE_DIR', 'store'),
                 ('XDG_CONFIG_HOME', 'xdg-config'), ('XDG_CONFIG_DIRS', 'xdg-config-dirs'),
                 ('XDG_CACHE_HOME', 'xdg-cache'), ('XDG_DATA_HOME', 'xdg-data'),
                 ('XDG_STATE_HOME', 'xdg-state'),
                 ('APPDATA', 'appdata'), ('LOCALAPPDATA', 'local-appdata'),
                 ('TMPDIR', 'tmp'), ('TMP', 'tmp'), ('TEMP', 'tmp'),
                 ('CARGO_HOME', 'cargo-home'), ('RUSTUP_HOME', 'rustup-home'),
                 ('CARGO_TARGET_DIR', 'cargo-target'),
                 ('PNPM_HOME', 'pnpm-home'), ('UV_CACHE_DIR', 'uv-cache'),
                 ('UV_TOOL_DIR', 'uv-tools'), ('PIP_CACHE_DIR', 'pip-cache'),
                 ('npm_config_cache', 'npm-cache'), ('npm_config_prefix', 'npm-prefix'))

# The only names copied from the caller's environment. A locale and a time
# zone are needed to read the output; nothing else about the caller's shell
# may reach a child.
INHERITED_KEYS = ('LANG', 'LC_ALL', 'LC_CTYPE', 'TZ', 'TERM')
# Windows children need these to start at all; they name the running system,
# not a user's configuration.
WINDOWS_KEYS = ('SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'COMSPEC', 'PATHEXT',
                'PROCESSOR_ARCHITECTURE', 'NUMBER_OF_PROCESSORS')
# PATH is rebuilt from these and never inherited: a caller's PATH carries
# its shims, version managers and globally installed package managers.
SYSTEM_DIRECTORIES = ('/usr/bin', '/bin')
WINDOWS_DIRECTORIES = ('System32', 'System32\\Wbem',
                       'System32\\WindowsPowerShell\\v1.0')


def isolated_environment(source, base, state):
    """The environment every child of this script runs with.

    Built from a whitelist, not from `source`: only INHERITED_KEYS are copied
    from the caller's environment and PATH is rebuilt from the system
    directories. Everything else a child sees is set here -- each location in
    ISOLATED_DIRS under the run's `base` -- or set by the scenario that needs
    it (the loopback registry's `npm_config_registry`, an npm policy key). A
    developer's exported index, proxy, toolchain or cache setting therefore
    cannot change what a scenario does.
    """
    environment = {name: source[name] for name in INHERITED_KEYS if name in source}
    for name, relative in ISOLATED_DIRS:
        directory = (state if name.startswith('OSDK_') else base) / relative
        environment[name] = str(directory)
    if os.name == 'nt':
        environment.update({name: source[name] for name in WINDOWS_KEYS
                            if name in source})
        system_root = environment.get('SYSTEMROOT', '')
        directories = [os.path.join(system_root, part) for part in WINDOWS_DIRECTORIES]
    else:
        directories = SYSTEM_DIRECTORIES
    environment['PATH'] = os.pathsep.join(directories)
    return environment


# An index or proxy URL often carries its credential in the userinfo or in a
# query parameter. The recorder keeps the URL -- which index, which host, which
# package path is what makes a receipt reproducible -- and masks only that.
URL_USERINFO = re.compile(r'(?<=://)[^/@\s]+@')
URL_QUERY_PAIR = re.compile(r'([?&][^=&\s#]+=)([^&#\s]*)')
SECRET_QUERY_MARKERS = ('token', 'secret', 'password', 'passwd', 'key', 'auth',
                        'credential', 'signature')


def _mask_secret_query(match):
    # Decode the name for comparison only. A shared access signature uses
    # the short key sig, which can also arrive percent-encoded.
    key = unquote_plus(match.group(1)[1:-1]).lower()
    if key == 'sig' or any(marker in key for marker in SECRET_QUERY_MARKERS):
        return match.group(1) + '<redacted>'
    return match.group(0)


def redact(text):
    """Mask credentials inside every URL in `text`.

    `scheme://user:pass@host/path` becomes `scheme://<redacted>@host/path` and
    the value of a sensitive query parameter becomes `<redacted>`; the rest of
    the URL stays readable.
    """
    text = URL_USERINFO.sub('<redacted>@', text)
    return URL_QUERY_PAIR.sub(_mask_secret_query, text)


def redacted(value):
    """`redact` applied to every string inside a receipt's nested structure."""
    if isinstance(value, str):
        return redact(value)
    if isinstance(value, dict):
        return {key: redacted(item) for key, item in value.items()}
    if isinstance(value, list):
        return [redacted(item) for item in value]
    return value


def _redacting_excepthook(kind, value, trace):
    """Print an uncaught error with its credentials masked.

    An assertion message quotes the command output that failed, and that
    output can contain an index or proxy URL. The traceback is the script's
    own evidence, so it gets the same masking as the receipts.
    """
    sys.stderr.write(redact(''.join(traceback.format_exception(kind, value, trace))))


sys.excepthook = _redacting_excepthook

with tempfile.TemporaryDirectory(prefix='osdk-deps-live-') as temporary:
    base = Path(temporary)
    root = base / 'repo'
    root.mkdir()
    state = Path(args.state_prefix).resolve() if args.state_prefix else base / 'state'
    environment = isolated_environment(os.environ, base, state)
    # A redirected TMPDIR that does not exist yet would send the children
    # back to the system temp directory or fail them outright.
    for name, _relative in ISOLATED_DIRS:
        Path(environment[name]).mkdir(parents=True, exist_ok=True)

    # Every run records, so a broken recorder fails the task entry itself
    # instead of only a manual `--record-dir` invocation. The default goes away
    # with `base`; pass --record-dir to keep the receipts.
    record_root = (Path(args.record_dir).resolve() if args.record_dir
                   else base / 'records')
    record_root.mkdir(parents=True, exist_ok=True)
    sequence = [0]
    # Record every variable so a run is reproducible, but never write a secret
    # value into the evidence bundle. A variable whose name marks it as a
    # credential is replaced whole; every other string -- argv, the two
    # streams, the environment values, the cleanup notes -- keeps its content
    # and loses only the credentials inside its URLs.
    secret_markers = ('TOKEN', 'SECRET', 'PASSWORD', 'PASSWD', 'CREDENTIAL',
                      'API_KEY', 'PRIVATE_KEY', 'AUTH')

    def recorded_env():
        visible, hidden = {}, []
        for key, value in environment.items():
            if any(marker in key.upper() for marker in secret_markers):
                visible[key] = '<redacted>'
                hidden.append(key)
            else:
                visible[key] = value
        return visible, hidden

    def text_of(value):
        """Decode a captured stream that may be bytes.

        `subprocess.TimeoutExpired.stdout`/`stderr` are bytes even under
        `text=True`; writing them straight to a text file raised a second
        exception and lost the partial output the record exists to keep.
        """
        if value is None:
            return ''
        if isinstance(value, bytes):
            return value.decode(errors='replace')
        return value

    def record(label, argv, cwd, rc, elapsed, timed_out, stdout_text, stderr_text, timeout,
               cleanup=None):
        """Write one subprocess attempt under its own directory.

        Kept separate from the assertion so a failure is still recorded: the
        return code, the actual elapsed time against the bound, whether it
        timed out, and the two streams apart. A harness that only sees this
        script's exit code cannot distinguish a real command failure.

        Only the copy written here is masked; the caller keeps the raw output
        for its own assertions, and the child saw the real environment.
        """
        raw_stdout, raw_stderr = text_of(stdout_text), text_of(stderr_text)
        stdout_text, stderr_text = redact(raw_stdout), redact(raw_stderr)
        sequence[0] += 1
        slug = ''.join(ch if ch.isalnum() or ch in '-_.' else '-' for ch in redact(label))[:80]
        destination = record_root / f'{sequence[0]:03d}-{slug}'
        destination.mkdir(parents=True, exist_ok=True)
        (destination / 'stdout.log').write_text(stdout_text)
        (destination / 'stderr.log').write_text(stderr_text)
        visible_env, hidden_env = recorded_env()
        (destination / 'meta.json').write_text(json.dumps(redacted({
            'argv': list(map(str, argv)), 'cwd': str(cwd), 'env': visible_env,
            'redacted_env_keys': hidden_env,
            'rc': rc, 'elapsed_seconds': elapsed, 'timeout_seconds': timeout,
            'timed_out': timed_out, 'stdout_bytes': len(raw_stdout),
            'stderr_bytes': len(raw_stderr), 'cleanup': cleanup or [],
        }), indent=2))

    def write(path, text):
        path = root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def check_success(rc, combined, success):
        """The one success gate: `run`, direct commands and the self-test.

        Centralised so the self-test exercises the same assertion the live
        commands do -- replacing it with a tautology must turn the self-test
        red instead of leaving it green.
        """
        assert (rc == 0) == success, combined

    # How long a timed-out command gets to be killed and drained before the
    # receipt is written anyway. The old code killed only the outer PID and then
    # called an unbounded `communicate()`; an npm child that survived and still
    # held the pipe kept EOF from arriving, so this entry -- and every later one
    # in `finish_all` -- never got recorded.
    CLEANUP_TIMEOUT = 5.0

    def _descendants(root_pid):
        """Every live descendant of `root_pid`, parents before children.

        A descendant that calls `setsid` leaves the process group, so `killpg`
        alone misses it -- and osdk's own task runner does exactly that. The
        parent links are read while the parent is still alive, because killing
        it first would reparent the survivor and lose the trail.
        """
        children = {}
        proc = Path('/proc')
        if proc.is_dir():
            for entry in proc.iterdir():
                if not entry.name.isdigit():
                    continue
                try:
                    data = (entry / 'stat').read_bytes()
                except OSError:
                    continue
                try:
                    fields = data.rsplit(b')', 1)[1].split()
                    parent = int(fields[1])
                except (IndexError, ValueError):
                    continue
                children.setdefault(parent, []).append(int(entry.name))
        else:
            # No /proc (macOS): ask pgrep one level at a time.
            pending = [root_pid]
            while pending:
                parent = pending.pop()
                try:
                    result = subprocess.run(['pgrep', '-P', str(parent)],
                                            capture_output=True, text=True,
                                            timeout=CLEANUP_TIMEOUT)
                except Exception:
                    continue
                for line in result.stdout.split():
                    if line.isdigit():
                        child = int(line)
                        children.setdefault(parent, []).append(child)
                        pending.append(child)
        found, stack = [], [root_pid]
        while stack:
            current = stack.pop()
            for child in children.get(current, []):
                found.append(child)
                stack.append(child)
        return found

    def _kill_tree(entry):
        """Kill the spawned command and its descendants, not just its PID.

        POSIX: collect the descendants first (osdk's task runner `setsid`s its
        child out of the group), then `killpg`, then signal each collected PID.
        Windows: `taskkill /T` walks the parent-child tree. A cleanup error is
        recorded but never allowed to stop the receipt from being written.
        """
        process = entry['process']
        notes = []
        if os.name == 'nt':
            try:
                result = subprocess.run(
                    ['taskkill', '/F', '/T', '/PID', str(process.pid)],
                    capture_output=True, text=True, timeout=CLEANUP_TIMEOUT)
                notes.append({'task': 'taskkill', 'rc': result.returncode,
                              'stdout': result.stdout.strip(),
                              'stderr': result.stderr.strip()})
            except Exception as error:
                notes.append({'task': 'taskkill', 'error': repr(error)})
        else:
            try:
                descendants = _descendants(process.pid)
            except Exception as error:
                descendants = []
                notes.append({'task': 'descendants', 'error': repr(error)})
            try:
                os.killpg(os.getpgid(process.pid), signal.SIGKILL)
                notes.append({'task': 'killpg', 'signal': 'SIGKILL',
                              'pid': process.pid})
            except ProcessLookupError:
                notes.append({'task': 'killpg', 'pid': process.pid,
                              'note': 'process group already gone'})
            except Exception as error:
                notes.append({'task': 'killpg', 'error': repr(error)})
            killed, gone = [], []
            for pid in reversed(descendants):
                try:
                    os.kill(pid, signal.SIGKILL)
                    killed.append(pid)
                except ProcessLookupError:
                    gone.append(pid)
                except Exception as error:
                    notes.append({'task': 'kill', 'pid': pid, 'error': repr(error)})
            try:
                process.kill()
            except ProcessLookupError:
                pass
            except Exception as error:
                notes.append({'task': 'kill-root', 'error': repr(error)})
            notes.append({'task': 'descendants', 'killed': killed,
                          'already_gone': gone})
        return notes

    def _longer(first, second):
        """Keep the longer of two partial captures of one stream.

        A retried `communicate` may return the whole accumulated output or only
        what it read this call depending on the platform; the longer capture is
        the safe one either way.
        """
        left, right = text_of(first), text_of(second)
        return left if len(left) >= len(right) else right

    def spawn(label, argv, cwd):
        """Start a command in its own process group and remember when it started.

        Timing begins at spawn, so waiting for a lock or a gate is part of the
        recorded elapsed time. The new group is what lets `finish` reap the whole
        tree instead of orphaning the package manager's children.
        """
        argv = [str(part) for part in argv]
        options = ({'creationflags': subprocess.CREATE_NEW_PROCESS_GROUP}
                   if os.name == 'nt' else {'start_new_session': True})
        process = subprocess.Popen(argv, cwd=cwd, env=environment, text=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   **options)
        return {'label': label, 'argv': argv, 'cwd': cwd, 'process': process,
                'started': time.monotonic(), 'recorded': False}

    def finish(entry, timeout):
        """Wait for a spawned command and always write its receipt.

        On timeout the partial output is kept, the whole process tree is killed,
        and both the post-kill drain and the final wait are bounded. If a
        survivor keeps the pipe open past that bound, the receipt is still
        written with `timed_out=true` and a cleanup note, so `finish_all` can
        record the other commands.
        """
        if entry['recorded']:
            return entry['output'], entry['rc']
        process = entry['process']
        timed_out = False
        cleanup = []
        output = errors = None
        try:
            output, errors = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as expired:
            timed_out = True
            output, errors = expired.output, expired.stderr
            cleanup.extend(_kill_tree(entry))
            try:
                drained_out, drained_err = process.communicate(timeout=CLEANUP_TIMEOUT)
                output = _longer(drained_out, output)
                errors = _longer(drained_err, errors)
            except subprocess.TimeoutExpired as still_open:
                output = _longer(still_open.output, output)
                errors = _longer(still_open.stderr, errors)
                cleanup.append({'task': 'drain',
                                'note': 'output pipe still open after tree kill'})
                # Close the pipes so this receipt can be written; a survivor
                # that escaped the group cannot hold the acceptance run hostage.
                for name in ('stdout', 'stderr'):
                    stream = getattr(process, name)
                    try:
                        if stream is not None:
                            stream.close()
                    except Exception as error:
                        cleanup.append({'task': 'close-' + name, 'error': repr(error)})
                try:
                    process.wait(timeout=CLEANUP_TIMEOUT)
                except subprocess.TimeoutExpired:
                    cleanup.append({'task': 'wait',
                                    'note': 'process did not exit after tree kill'})
        output, errors = text_of(output), text_of(errors)
        elapsed = time.monotonic() - entry['started']
        rc = process.returncode
        record(entry['label'], entry['argv'], entry['cwd'], rc, elapsed,
               timed_out, output, errors, timeout, cleanup)
        print(redact(output + errors), flush=True)
        entry.update(recorded=True, output=output + errors, rc=rc,
                     timed_out=timed_out, elapsed=elapsed)
        return entry['output'], rc

    def finish_all(entries, timeout):
        """Record every spawned process, even after an earlier one failed.

        Each entry is finished independently, so a cleanup problem on one hung
        command does not stop the receipts for the others.
        """
        for entry in entries:
            if entry is None or entry['recorded']:
                continue
            try:
                finish(entry, timeout)
            except Exception as error:
                print(redact(f'finish_all: {entry["label"]}: {error!r}'), flush=True)

    def execute(argv, cwd, label, timeout, success):
        """Run one command through the recorder and the shared success gate.

        Used by `run`, the direct interpreter imports and the self-test, so none
        of them can drift from the recorded rc/timed-out contract. A timeout is
        recorded as `timed_out=true` and then fails the gate, rather than
        escaping before the receipt exists.
        """
        argv = [str(part) for part in argv]
        print(redact('$ ' + ' '.join(argv)), flush=True)
        entry = spawn(label, argv, cwd)
        combined, rc = finish(entry, timeout)
        check_success(rc, combined, success)
        return combined

    def run(*arguments, cwd=root, success=True):
        # The first `deps` installs every tool and closure in this isolated
        # state; on a cold package cache that legitimately exceeds four minutes,
        # and a slow mirror can push a single tool download well past ten.
        # Keep a bound so a real hang still fails, but not one that turns a
        # slow first download into a false failure.
        return execute([binary, *arguments], cwd,
                       'osdk-' + '-'.join(arguments), 1800, success)

    def node_require(cwd, module, success=True):
        # Resolves from the member directory the way a build script would: a
        # hoisted workspace package is reachable, a cleared one is not.
        return run('exec', '--no-deps', '--', 'node', '-e', f'require("{module}")',
                   cwd=cwd, success=success)

    def sha256(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def npm_inventory(workspace, receipt=None):
        receipt = receipt or workspace / 'node_modules/.package-lock.json'
        packages = json.loads(receipt.read_text())['packages']
        inventory = {}
        for relative, package in packages.items():
            if not relative:
                continue
            installed = workspace / relative
            link = bool(package.get('link'))
            target = None
            if link:
                assert installed.is_symlink(), (relative, installed)
                target = os.path.relpath(installed.resolve(), workspace).replace(os.sep, '/')
            else:
                assert installed.is_dir(), (relative, installed)
            inventory[relative.replace('\\', '/')] = (
                package.get('version'),
                link,
                target,
            )
        return inventory

    def assert_same_npm_inventory(expected, actual):
        assert actual == expected, (
            sorted(set(expected) - set(actual)),
            sorted(set(actual) - set(expected)),
            sorted(path for path in set(expected) & set(actual)
                   if expected[path] != actual[path]),
        )

    if args.self_test:
        # A green acceptance run only means something if the checks fail when
        # they should. Prove here, before any real scenario:
        # 1. a command that exits 7 is recorded with its real rc, and the
        #    same success gate `run` uses rejects it;
        # 2. a nested version mutation is rejected by the inventory comparison
        #    even when a package with the same name exists elsewhere;
        #    the child environment is built from a whitelist, redirects every
        #    ecosystem location, and the receipt shows that environment;
        #    a URL credential reaches the child but not the evidence;
        # 3. a timed-out command keeps the output it had already written;
        # 4. a timed-out command's whole process tree is killed and the receipt
        #    returns within the bound, even while a grandchild that ignores
        #    SIGTERM holds the pipe;
        # 5. `finish_all` still records the other commands after one fails;
        # 6. the real osdk -> task child chain is reaped the same way;
        # 7. on Windows, the same tree is reaped by `taskkill /T`.
        argv = [sys.executable, '-c', 'import sys; sys.exit(7)']
        try:
            execute(argv, root, 'self-test-exit7', 30, True)
        except AssertionError:
            pass
        else:
            raise AssertionError('the success gate accepted rc=7')
        baseline = {'node_modules/a': ('1.0.0', False, None),
                    'node_modules/a/node_modules/b': ('2.0.0', False, None)}
        mutated = dict(baseline)
        mutated['node_modules/a/node_modules/b'] = ('0.0.0-mutated', False, None)
        try:
            assert_same_npm_inventory(baseline, mutated)
        except AssertionError:
            pass
        else:
            raise AssertionError('the inventory comparison accepted a nested version mutation')

        # 2b. The child environment is built from a whitelist. Check the
        # builder on a polluted shell, because the real one may happen to be
        # clean and would then prove nothing: an index, a proxy, a toolchain
        # location, a cache, an npm setting and an unrelated variable are all
        # fed in, and only the locale may come out.
        fake_url = 'https://user:fake-password@127.0.0.1:1/index?token=fake-token'
        fake_secrets = ('fake-password', 'fake-token')
        polluted = {'PATH': '/elsewhere/bin:/usr/bin', 'HOME': '/elsewhere/home',
                    'LANG': 'C.UTF-8', 'SHELL': '/elsewhere/shell',
                    'UV_INDEX_URL': fake_url, 'UV_EXTRA_INDEX_URL': '/elsewhere/uv-extra',
                    'PIP_INDEX_URL': '/elsewhere/pip-index',
                    'PIP_EXTRA_INDEX_URL': '/elsewhere/pip-extra',
                    'npm_config_registry': '/elsewhere/npm-registry',
                    'HTTP_PROXY': '/elsewhere/http-proxy', 'HTTPS_PROXY': '/elsewhere/https-proxy',
                    'ALL_PROXY': '/elsewhere/all-proxy', 'NO_PROXY': '/elsewhere/no-proxy',
                    'CARGO_HOME': '/elsewhere/cargo', 'RUSTUP_HOME': '/elsewhere/rustup',
                    'CARGO_TARGET_DIR': '/elsewhere/cargo-target',
                    'CARGO_REGISTRIES_CRATES_IO_PROTOCOL': '/elsewhere/cargo-protocol',
                    'PNPM_HOME': '/elsewhere/pnpm', 'UV_CACHE_DIR': '/elsewhere/uv-cache',
                    'UV_TOOL_DIR': '/elsewhere/uv-tools', 'PIP_CACHE_DIR': '/elsewhere/pip-cache',
                    'npm_config_cache': '/elsewhere/npm-cache',
                    'npm_config_prefix': '/elsewhere/npm-prefix',
                    'NODE_ENV': 'production', 'npm_config_omit': 'dev',
                    'NPM_CONFIG_USERCONFIG': '/elsewhere/npmrc',
                    'Npm_Config_Proxy': '/elsewhere/npm-proxy',
                    'OSDK_TRUSTED_CONFIG_PATHS': '/elsewhere/trusted'}
        isolated = isolated_environment(polluted, base, state)
        expected = {'LANG', 'PATH'} | {name for name, _ in ISOLATED_DIRS}
        assert set(isolated) == expected, sorted(set(isolated) ^ expected)
        assert '/elsewhere/bin' not in isolated['PATH'].split(os.pathsep), isolated['PATH']
        if os.name != 'nt':
            assert isolated['PATH'] == os.pathsep.join(SYSTEM_DIRECTORIES), isolated['PATH']
        for name, _relative in ISOLATED_DIRS:
            assert isolated[name] != polluted.get(name), (name, isolated[name])
            assert Path(isolated[name]).is_dir(), (name, isolated[name])
            under = state if name.startswith('OSDK_') else base
            assert Path(isolated[name]).is_relative_to(under), (name, isolated[name])

        # The environment the live commands really get is the same builder run
        # on this script's own launch environment. Whoever starts the script
        # may have exported an index, a proxy or a toolchain location; ask a
        # real child what it sees, because that is what the scenarios get.
        allowed = {'PATH', *INHERITED_KEYS, *WINDOWS_KEYS,
                   *(name for name, _ in ISOLATED_DIRS)}
        assert set(environment) <= allowed, sorted(set(environment) - allowed)
        probe = ('import json, os, sys; '
                 'json.dump({name: os.environ.get(name) for name in sys.argv[1:]}, sys.stdout)')
        # Every isolated location, plus the names a polluted launch is most
        # likely to carry. No scenario has run yet, so none of the latter may
        # be present in a child.
        outside = ('UV_INDEX_URL', 'UV_EXTRA_INDEX_URL', 'PIP_INDEX_URL',
                   'PIP_EXTRA_INDEX_URL', 'npm_config_registry', 'HTTP_PROXY',
                   'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY',
                   'CARGO_REGISTRIES_CRATES_IO_PROTOCOL', 'RUSTUP_DIST_SERVER',
                   'NODE_ENV', 'npm_config_omit', 'npm_config_userconfig',
                   'NPM_CONFIG_USERCONFIG', 'Npm_Config_Proxy',
                   'OSDK_TRUSTED_CONFIG_PATHS')
        names = [*(name for name, _ in ISOLATED_DIRS), 'PATH', *outside]
        combined = execute([sys.executable, '-c', probe, *names], root,
                           'self-test-child-environment', 30, True)
        child = json.loads(combined)
        assert child['PATH'] == environment['PATH'], child['PATH']
        for name, _relative in ISOLATED_DIRS:
            assert child[name] == environment[name], (name, child[name])
            # osdk's own state may live in a `--state-prefix` outside `base`.
            under = state if name.startswith('OSDK_') else base
            assert Path(child[name]).is_relative_to(under), \
                f'{name} is not redirected to the run directory: {child[name]}'
            assert Path(child[name]).is_dir(), (name, child[name])
        leaked = {name: child[name] for name in outside if child[name] is not None}
        assert not leaked, f'the child inherited these from the launch environment: {leaked}'
        # The receipt is what an acceptance check reproduces from, so its
        # environment list must show the isolated values, not the shell's.
        receipt = json.loads(sorted(record_root.glob('*/meta.json'))[-1].read_text())
        for name, _relative in ISOLATED_DIRS:
            assert receipt['env'][name] == environment[name], (name, receipt['env'][name])
        assert not set(outside) & set(receipt['env']), receipt['env']

        # 2c. A scenario that needs an index or a proxy sets it on the real
        # environment and the child must see the real value. The evidence --
        # the receipt's environment, argv and both streams -- must keep the
        # URL and lose only its credentials. A variable named as a credential
        # is still replaced whole. Repeated or encoded signatures must
        # disappear without hiding the ordinary query values around them.
        proxy_url = 'http://proxy-user:fake-password@127.0.0.1:1/'
        sas_url = ('https://storage.example.invalid/packages/a.whl'
                   '?sv=2023-11-03&sig=fake-signature&si%67=fake-encoded&SIG=fake-repeat&sp=r')
        fake_secrets = (*fake_secrets, 'fake-signature', 'fake-encoded', 'fake-repeat')
        environment.update(UV_INDEX_URL=fake_url, HTTPS_PROXY=proxy_url,
                           PIP_INDEX_URL=sas_url, NPM_TOKEN='fake-token')
        try:
            entry = spawn('self-test-redaction',
                          [sys.executable, '-c',
                           'import os, sys; print(os.environ["UV_INDEX_URL"]); '
                           'print(os.environ["PIP_INDEX_URL"]); '
                           'print(os.environ["HTTPS_PROXY"], file=sys.stderr); '
                           'sys.stderr.write(sys.argv[1]); '
                           'print(sys.argv[2])', sas_url, fake_url], root)
            combined, rc = finish(entry, 30)
        finally:
            for name in ('UV_INDEX_URL', 'HTTPS_PROXY', 'PIP_INDEX_URL', 'NPM_TOKEN'):
                environment.pop(name, None)
        assert rc == 0, combined
        assert fake_url in combined and proxy_url in combined and combined.count(sas_url) == 2, \
            'the child did not see the real URL the scenario set'
        receipt_dir = sorted(record_root.glob('*-self-test-redaction'))[-1]
        for name in ('meta.json', 'stdout.log', 'stderr.log'):
            text = (receipt_dir / name).read_text()
            assert '<redacted>' in text, f'{name} has no <redacted> marker'
            assert not any(secret in text for secret in fake_secrets), \
                f'{name} wrote a URL credential into the evidence'
            # Only the credential is masked: the index, the package path and
            # the non-secret query keys stay readable.
            assert 'sig=<redacted>' in text, f'{name} lost the sig key of the SAS URL'
            assert 'sv=2023-11-03&' in text and '&sp=r' in text, \
                f'{name} masked a non-secret query key'
        receipt = json.loads((receipt_dir / 'meta.json').read_text())
        assert receipt['env']['UV_INDEX_URL'] == 'https://<redacted>@127.0.0.1:1/index?token=<redacted>', \
            receipt['env']['UV_INDEX_URL']
        assert receipt['env']['PIP_INDEX_URL'] == (
            'https://storage.example.invalid/packages/a.whl'
            '?sv=2023-11-03&sig=<redacted>&si%67=<redacted>&SIG=<redacted>&sp=r'), receipt['env']['PIP_INDEX_URL']
        assert receipt['argv'][3] == receipt['env']['PIP_INDEX_URL'], receipt['argv']
        assert receipt['env']['NPM_TOKEN'] == '<redacted>', receipt['env']['NPM_TOKEN']
        assert 'NPM_TOKEN' in receipt['redacted_env_keys'], receipt['redacted_env_keys']
        # An uncaught assertion quotes the command output that failed. The
        # traceback the script prints on failure is masked the same way.
        buffer = io.StringIO()
        with contextlib.redirect_stderr(buffer):
            sys.excepthook(AssertionError, AssertionError('failed: ' + fake_url + ' ' + sas_url), None)
        assert '<redacted>' in buffer.getvalue(), buffer.getvalue()
        assert not any(secret in buffer.getvalue() for secret in fake_secrets), \
            'the failure traceback wrote a URL credential'

        # 3. Partial output survives the timeout and is marked timed_out.
        partial = ('import sys, time; sys.stdout.write("real-child-stdout\\n"); '
                   'sys.stdout.flush(); sys.stderr.write("real-child-stderr\\n"); '
                   'sys.stderr.flush(); time.sleep(30)')
        entry = spawn('self-test-timeout-output', [sys.executable, '-c', partial], root)
        combined, rc = finish(entry, 0.2)
        assert entry['timed_out'], 'the timeout probe did not record timed_out'
        assert entry['elapsed'] < 15, entry['elapsed']
        assert 'real-child-stdout' in combined, combined
        assert 'real-child-stderr' in combined, combined
        assert rc is not None, rc

        # 4. The grandchild writes a heartbeat while the parent holds the pipe.
        # Killing only the parent leaves the heartbeat growing and EOF pending;
        # the tree kill stops it and the receipt returns inside the bound.
        tree_child = base / 'self-test-tree-child.py'
        # The child ignores the graceful signal, so only the tree kill's SIGKILL
        # can stop it; a cleanup that merely asks nicely would leave it running.
        tree_child.write_text(
            'import pathlib, signal, sys, time\n'
            'signal.signal(signal.SIGTERM, signal.SIG_IGN)\n'
            'path = pathlib.Path(sys.argv[1])\n'
            'while True:\n'
            "    with open(path, 'a') as handle:\n"
            "        handle.write('x')\n"
            '    time.sleep(0.2)\n')
        tree_parent = base / 'self-test-tree-parent.py'
        tree_parent.write_text(
            'import subprocess, sys, time\n'
            'subprocess.Popen([sys.executable, sys.argv[1], sys.argv[2]])\n'
            "print('parent-started', flush=True)\n"
            'time.sleep(30)\n')
        heartbeat = base / 'self-test-tree-heartbeat'
        entry = spawn('self-test-tree',
                      [sys.executable, str(tree_parent), str(tree_child), str(heartbeat)], root)
        deadline = time.monotonic() + 10
        while not heartbeat.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        assert heartbeat.exists(), 'the grandchild never started; the probe did not build a tree'
        combined, rc = finish(entry, 0.5)
        assert entry['timed_out'], 'the tree probe did not record timed_out'
        assert entry['elapsed'] < 15, entry['elapsed']
        assert 'parent-started' in combined, combined
        assert rc is not None, rc
        size = heartbeat.stat().st_size
        time.sleep(0.8)
        assert heartbeat.stat().st_size == size, \
            'the grandchild kept running after the tree kill'

        # 5. A failing command and a hung one in one `finish_all` both get a
        # receipt; a failure on one must not skip the other.
        failing = spawn('self-test-failing',
                        [sys.executable, '-c', 'import sys; sys.exit(3)'], root)
        lingering = spawn('self-test-lingering',
                          [sys.executable, '-c',
                           'import signal, time; '
                           'signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(30)'],
                          root)
        finish_all([failing, lingering], 0.3)
        assert failing['recorded'] and failing['rc'] == 3, failing
        assert lingering['recorded'] and lingering['timed_out'], lingering
        assert lingering['elapsed'] < 15, lingering['elapsed']
        assert lingering['process'].poll() is not None, \
            'the lingering child survived the tree kill'

        # 6. The same reaping through a real `osdk run` task that starts a child
        # holding the pipe. This is the live script's actual process chain.
        if binary.is_file():
            hold = base / 'self-test-hold'
            hold.mkdir()
            hold_heartbeat = hold / 'child-heartbeat'
            hold_child = hold / 'child.py'
            hold_child.write_text(
                'import pathlib, signal, sys, time\n'
                'signal.signal(signal.SIGTERM, signal.SIG_IGN)\n'
                'path = pathlib.Path(sys.argv[1])\n'
                "print('hold-child-stdout', flush=True)\n"
                'while True:\n'
                "    with open(path, 'a') as handle:\n"
                "        handle.write('x')\n"
                '    time.sleep(0.2)\n')
            (hold / 'osdk.toml').write_text(
                '[tasks.hold]\nrun = [{ argv = [' + ', '.join(
                    json.dumps(part) for part in
                    (sys.executable, str(hold_child), str(hold_heartbeat))) + '] }]\n')
            execute([binary, '--yes', 'trust', str(hold / 'osdk.toml')], hold,
                    'self-test-trust', 60, True)
            entry = spawn('self-test-osdk-hold', [binary, 'run', 'hold'], hold)
            deadline = time.monotonic() + 30
            while not hold_heartbeat.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            assert hold_heartbeat.exists(), 'the osdk task never started its child'
            combined, rc = finish(entry, 0.5)
            assert entry['timed_out'], 'the osdk child probe did not record timed_out'
            assert entry['elapsed'] < 15, entry['elapsed']
            assert 'hold-child-stdout' in combined, combined
            size = hold_heartbeat.stat().st_size
            time.sleep(0.8)
            assert hold_heartbeat.stat().st_size == size, \
                'the osdk task child kept running after the tree kill'
        else:
            print(f'SELF-TEST: skipped the osdk child probe; {binary} is missing', flush=True)

        # 7. Windows has no process group to signal: `_kill_tree` asks
        # `taskkill /T` to walk the parent-child tree. The same heartbeat
        # proves the grandchild was collected; without `/T` only the parent
        # dies and the heartbeat keeps growing.
        if os.name == 'nt':
            taskkill_heartbeat = base / 'self-test-taskkill-heartbeat'
            entry = spawn('self-test-taskkill-tree',
                          [sys.executable, str(tree_parent), str(tree_child),
                           str(taskkill_heartbeat)], root)
            deadline = time.monotonic() + 10
            while not taskkill_heartbeat.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            assert taskkill_heartbeat.exists(), \
                'the grandchild never started; the taskkill probe did not build a tree'
            combined, rc = finish(entry, 0.5)
            assert entry['timed_out'], 'the taskkill probe did not record timed_out'
            assert entry['elapsed'] < 15, entry['elapsed']
            assert 'parent-started' in combined, combined
            assert rc is not None, rc
            size = taskkill_heartbeat.stat().st_size
            time.sleep(0.8)
            assert taskkill_heartbeat.stat().st_size == size, \
                'the grandchild kept running after taskkill /T'
            print('SELF-TEST: taskkill /T reaped the grandchild', flush=True)
        else:
            print('SELF-TEST: skipped the taskkill /T probe; it runs only on Windows',
                  flush=True)

        print('SELF-TEST: rc=7 rejected; nested version mutation rejected; environment built '
              'from a whitelist; URL credentials masked in the evidence; '
              'timeout output kept; process tree reaped; finish_all survived a failure',
              flush=True)
        sys.exit(0)

    tools = '[tools]\nnode="24.19.0"\npython="3.12.12"\npnpm="11.25.0"\n"pypi:uv"="0.12.23"\n'
    declarations = '\n'.join(f'[deps.projects."{path}".{provider}]\ntimeout="2m"\n'
                              for path, provider in [('npm', 'npm'), ('pnpm', 'pnpm'),
                                                     ('requirements', 'pip-requirements'), ('js', 'pnpm'), ('py', 'uv')])
    write('osdk.toml', tools + declarations)
    for directory, manager in [('npm', 'npm@11.9.0'), ('pnpm', 'pnpm@11.25.0')]:
        write(f'{directory}/package.json', json.dumps({'name': directory, 'private': True,
              'packageManager': manager, 'dependencies': {'is-number': '7.0.0'}}))
    write('requirements/requirements.txt', 'idna==3.10\n')
    write('js/package.json', '{"name":"js-root","private":true,"packageManager":"pnpm@11.25.0"}')
    write('js/pnpm-workspace.yaml', "packages: ['packages/*', '!packages/excluded']\n")
    for name, package, version in [('a', 'is-number', '7.0.0'), ('b', 'is-odd', '3.0.1')]:
        write(f'js/packages/{name}/package.json', json.dumps({'name': name, 'private': True, 'dependencies': {package: version}}))
    write('js/packages/excluded/package.json', 'invalid excluded sentinel')
    write('py/pyproject.toml', '[project]\nname="py-root"\nversion="0.1.0"\nrequires-python=">=3.12,<3.13"\n[tool.uv]\npackage=false\n[tool.uv.workspace]\nmembers=["packages/*"]\nexclude=["packages/excluded"]\n')
    for name, dependency in [('a', 'idna==3.10'), ('b', 'six==1.17.0')]:
        write(f'py/packages/{name}/pyproject.toml', f'[project]\nname="{name}"\nversion="0.1.0"\ndependencies=["{dependency}"]\n[tool.uv]\npackage=false\n')
    write('py/packages/excluded/pyproject.toml', 'invalid excluded sentinel')
    # One root invocation prepares known tools and installs every closure.
    run('deps')
    assert (root / 'npm/node_modules/is-number/package.json').is_file()
    assert (root / 'pnpm/node_modules/is-number/package.json').is_file()
    assert (root / 'js/packages/a/node_modules/is-number/package.json').is_file()
    assert not (root / 'js/packages/a/pnpm-lock.yaml').exists()
    for directory, modules in [('requirements', 'idna'), ('py', 'idna,six')]:
        python = root / directory / '.venv' / ('Scripts/python.exe' if os.name == 'nt' else 'bin/python')
        execute([python, '-c', 'import ' + modules], root, f'import-{directory}', 300, True)
    run('deps')  # Generated locks change the plan once to the locked form.
    assert 'would run in' not in run('deps', '--dry-run')
    text = run('deps', '--dry-run', '--force', '--filter', 'js/packages/a')
    assert text.count('would run in') == 1 and 'coverage expands' in text
    # Workspace declarations, member dependencies and membership affect freshness.
    original = (root / 'js/packages/a/package.json').read_text()
    write('js/packages/a/package.json', original.replace('7.0.0', '6.0.0'))
    assert 'would run in' in run('deps', '--dry-run', '--filter', 'js/packages/a')
    failure = run('deps', '--frozen', '--filter', 'js/packages/a', success=False)
    assert 'lockfile' in failure.lower(), failure
    assert 'would run in' in run('deps', '--dry-run', '--filter', 'js/packages/a')
    write('js/packages/a/package.json', original)
    write('py/packages/c/pyproject.toml', '[project]\nname="c"\nversion="0.1.0"\n[tool.uv]\npackage=false\n')
    assert 'would run in' in run('deps', '--dry-run', '--filter', 'py')
    shutil.rmtree(root / 'py/packages/c')
    saved = (root / 'py/packages/b/pyproject.toml').read_text()
    shutil.rmtree(root / 'py/packages/b')
    assert 'would run in' in run('deps', '--dry-run', '--filter', 'py')
    write('py/packages/b/pyproject.toml', saved)
    # Empty isolated uv cache plus a changed dependency must fail offline.
    environment['UV_CACHE_DIR'] = str(base / 'empty-uv-cache')
    write('requirements/requirements.txt', 'idna==3.9\n')
    failure = run('--offline', 'deps', '--force', '--filter', 'requirements', success=False)
    assert 'offline' in failure.lower() or 'network' in failure.lower(), failure
    assert 'would run in' in run('--offline', 'deps', '--dry-run', '--filter', 'requirements')
    environment['UV_CACHE_DIR'] = str(base / 'uv-cache')
    write('requirements/requirements.txt', 'idna==3.10\n')
    # Inheritance preserves cwd-independent effective configuration.
    write('npm/osdk.toml', 'extends="../osdk.toml"\n[deps.npm]\nauto=false\noutputs=[]\n')
    first = run('deps', '--list', '--all', '--explain', '--filter', 'npm')
    second = run('deps', '--list', '--all', '--explain', '--filter', 'npm', cwd=root / 'npm')
    assert first == second
    shutil.rmtree(root / 'npm/node_modules')
    run('install')
    assert not (root / 'npm/node_modules').exists(), 'auto=false must skip automatic materialization'
    run('deps', '--filter', 'npm')
    assert (root / 'npm/node_modules/is-number/package.json').is_file()
    (root / 'npm/osdk.toml').unlink()
    write('osdk.toml', tools + declarations + '[deps.projects."npm"]\ndisable=["npm"]\n')
    assert '//npm:npm' not in run('deps', '--list', '--all')
    # npm workspace: a member without a lock of its own uses the root lock and
    # keeps the member's own install scope instead of expanding to the root.
    write('ws/package.json', json.dumps({'name': 'ws-root', 'private': True,
          'workspaces': ['packages/*'], 'devDependencies': {'lodash': '4.17.21'}}))
    write('ws/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'dependencies': {'is-number': '7.0.0', 'is-odd': '3.0.1'}}))
    write('ws/packages/two/package.json', json.dumps({'name': 'two', 'version': '1.0.0',
          'dependencies': {'left-pad': '1.3.0'}}))
    write('ws/tools/standalone/package.json', json.dumps({'name': 'standalone',
          'dependencies': {'is-number': '7.0.0'}}))
    write('osdk.toml', tools + declarations + '\n'.join(
        f'[deps.projects."{path}".npm]\ntimeout="2m"\n'
        for path in ['ws', 'ws/packages/one', 'ws/packages/two', 'ws/tools/standalone',
                     'wsre', 'wsre/packages/a', 'wsre/packages/b',
                     'wsconc', 'wsconc/packages/one', 'wsconc/packages/two']))
    # npm folds `workspaces` into final include/exclude pattern sets before it
    # globs, and a later include only revokes an earlier exclusion when the
    # include *string* matches the exclusion glob. The three groups below are
    # the ones recorded for the ordered-pattern work; native npm membership is
    # the reference, so the expected members are spelled out per group rather
    # than inferred from a formula.
    for patterns, members in (
            (['packages/*', '!packages/b', 'packages/b'], ['a', 'b']),
            (['packages/*', '!packages/b', 'packages/?'], ['a']),
            (['packages/*', '!packages/*', 'packages/b'], ['a', 'b'])):
        write('wsre/package.json', json.dumps({'name': 'wsre-root', 'private': True,
              'workspaces': patterns}))
        for name in ['a', 'b']:
            write(f'wsre/packages/{name}/package.json',
                  json.dumps({'name': name, 'version': '1.0.0'}))
        run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
            '--ignore-scripts', '--offline', cwd=root / 'wsre')
        wsre_lock = root / 'wsre/package-lock.json'
        assert wsre_lock.is_file()
        native_packages = json.loads(wsre_lock.read_text())['packages']
        for name in ['a', 'b']:
            assert (f'packages/{name}' in native_packages) == (name in members), \
                (patterns, name, sorted(native_packages))
        wsre_sha = sha256(wsre_lock)
        included = members[0]
        wsre_preview = run('deps', '--frozen', '--no-install-tools', '--dry-run', '--explain',
                           '--filter', f'wsre/packages/{included}')
        assert 'npm ci --ignore-scripts' in wsre_preview, wsre_preview
        run('deps', '--frozen', '--no-install-tools', '--filter', f'wsre/packages/{included}')
        assert sha256(wsre_lock) == wsre_sha, 'the re-included member install must not rewrite the root lock'
        assert (root / f'wsre/node_modules/{included}').is_symlink(), \
            'the re-included member must be linked'
        for name in ['a', 'b']:
            if name in members:
                continue
            failure = run('deps', '--frozen', '--no-install-tools', '--dry-run',
                          '--filter', f'wsre/packages/{name}', success=False)
            assert 'npm workspace root' not in failure, failure
    # The root project's own non-frozen install creates the workspace lock.
    run('deps', '--filter', 'ws')
    root_lock = root / 'ws/package-lock.json'
    assert root_lock.is_file()
    lock_sha = sha256(root_lock)

    def clear_modules():
        for modules in [root / 'ws/node_modules', *[member / 'node_modules'
                                                    for member in (root / 'ws/packages').iterdir()]]:
            shutil.rmtree(modules, ignore_errors=True)

    # Native baseline: npm ci from the member directory with the managed Node.
    clear_modules()
    run('exec', '--no-deps', '--', 'npm', 'ci', '--ignore-scripts',
        cwd=root / 'ws/packages/one')
    native_receipt = root / 'ws/node_modules/.package-lock.json'
    native_inventory = npm_inventory(root / 'ws')
    nested_is_number = 'node_modules/is-odd/node_modules/is-number'
    assert native_inventory[nested_is_number][0] == '6.0.0', native_inventory
    assert any(link for _, link, _ in native_inventory.values()), native_inventory

    # Prove that the comparison is sensitive to a version change at one full
    # nested path, even when a package with the same name exists elsewhere.
    mutated_receipt = base / 'mutated-package-lock.json'
    shutil.copy2(native_receipt, mutated_receipt)
    mutated = json.loads(mutated_receipt.read_text())
    mutated['packages'][nested_is_number]['version'] = '0.0.0-mutated'
    mutated_receipt.write_text(json.dumps(mutated))
    try:
        assert_same_npm_inventory(
            native_inventory,
            npm_inventory(root / 'ws', mutated_receipt),
        )
    except AssertionError:
        pass
    else:
        raise AssertionError('the npm inventory comparison accepted a nested version mutation')
    clear_modules()

    # `--explain` is what prints the resolved workspace root; without it the
    # preview only shows the frozen command and its cwd.
    preview = run('deps', '--frozen', '--no-install-tools', '--dry-run', '--explain',
                  '--filter', 'ws/packages/one')
    assert 'npm ci --ignore-scripts' in preview, preview
    assert 'npm workspace root' in preview, preview
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/one')
    assert_same_npm_inventory(native_inventory, npm_inventory(root / 'ws'))
    assert sha256(root_lock) == lock_sha, 'the member install must not rewrite the root lock'
    member_osdk_lock = root / 'ws/packages/one/osdk.lock'
    recorded = member_osdk_lock.read_text()
    assert 'manifest = "package.json"' in recorded, recorded
    assert 'kind = "package-lock"' in recorded, recorded
    assert lock_sha in recorded, recorded
    # Relative to the member's osdk.lock, so the record follows the project
    # instead of naming the machine-specific absolute checkout path.
    assert 'path = "../../package-lock.json"' in recorded, recorded
    assert str(root) not in recorded, recorded
    assert 'coverage' not in recorded, recorded
    assert 'would run in' not in run(
        'deps', '--frozen', '--no-install-tools', '--dry-run',
        '--filter', 'ws/packages/one')

    # Removing the root lock must fail frozen before npm starts, name the root,
    # and leave no new member lock behind.
    saved_lock = root_lock.read_text()
    root_lock.unlink()
    failure = run('deps', '--frozen', '--no-install-tools', '--dry-run',
                  '--filter', 'ws/packages/one', success=False)
    assert 'npm workspace root' in failure, failure
    failure = run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/one',
                  success=False)
    assert 'npm workspace root' in failure, failure
    assert not (root / 'ws/packages/one/package-lock.json').exists()
    root_lock.write_text(saved_lock)

    # A changed member dependency makes the lock stale; npm ci refuses.
    original = (root / 'ws/packages/one/package.json').read_text()
    write('ws/packages/one/package.json', original.replace('3.0.1', '3.0.0'))
    failure = run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/one',
                  success=False)
    assert 'lock' in failure.lower(), failure
    write('ws/packages/one/package.json', original)

    # An undeclared child must not borrow the workspace root lock.
    failure = run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/tools/standalone',
                  success=False)
    assert 'npm workspace root' not in failure, failure

    # Members of one root share a `node_modules` that `npm ci` replaces as a
    # whole. Installing another member must invalidate the first one, and
    # selecting it again must reinstall instead of reporting the stale success.
    clear_modules()
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/one')
    assert (root / 'ws/node_modules/is-odd/package.json').is_file()
    assert not (root / 'ws/node_modules/left-pad').exists()
    node_require(root / 'ws/packages/one', 'is-odd')
    node_require(root / 'ws/packages/one', 'left-pad', success=False)
    run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/one')

    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/two')
    assert (root / 'ws/node_modules/left-pad/package.json').is_file()
    assert not (root / 'ws/node_modules/is-odd').exists()
    node_require(root / 'ws/packages/two', 'left-pad')
    node_require(root / 'ws/packages/two', 'is-odd', success=False)
    # `one` is not installed now: the preview must not call it fresh and verify
    # must fail instead of trusting the root receipt that no longer covers it.
    preview = run('deps', '--frozen', '--no-install-tools', '--dry-run', '--explain',
                  '--filter', 'ws/packages/one')
    assert 'is up to date' not in preview, preview
    assert 'covers a different member' in preview, preview
    failure = run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/one',
                  success=False)
    assert 'covers a different member' in failure, failure
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/one')
    assert (root / 'ws/node_modules/is-odd/package.json').is_file()
    assert not (root / 'ws/node_modules/left-pad').exists()
    node_require(root / 'ws/packages/one', 'is-odd')
    run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/one')
    assert sha256(root_lock) == lock_sha, 'switching members must not rewrite the root lock'

    # Selecting both members at once installs the union in one command; two
    # separate `npm ci` runs would leave only the second member installed.
    clear_modules()
    both = run('deps', '--frozen', '--no-install-tools',
               '--filter', 'ws/packages/one', '--filter', 'ws/packages/two')
    assert both.count('npm ci --ignore-scripts') == 1, both
    assert '--workspace=packages/one' in both and '--workspace=packages/two' in both, both
    assert (root / 'ws/node_modules/is-odd/package.json').is_file()
    assert (root / 'ws/node_modules/left-pad/package.json').is_file()
    node_require(root / 'ws/packages/one', 'is-odd')
    node_require(root / 'ws/packages/two', 'left-pad')
    run('deps', '--verify', '--no-install-tools',
        '--filter', 'ws/packages/one', '--filter', 'ws/packages/two')
    assert sha256(root_lock) == lock_sha, 'the coordinated install must not rewrite the root lock'

    # Two terminals installing different members of one root must serialize on
    # the ownership root lock and record a scope that matches the final tree.
    clear_modules()
    running = [spawn(f'concurrent-{member}', [binary, 'deps', '--frozen',
                   '--no-install-tools', '--force', '--filter', f'ws/packages/{member}'], root)
               for member in ('one', 'two')]
    try:
        for entry in running:
            output, rc = finish(entry, 600)
            assert rc == 0, output
    finally:
        finish_all(running, 0)
    present = {'one': (root / 'ws/node_modules/is-odd').exists(),
               'two': (root / 'ws/node_modules/left-pad').exists()}
    assert sum(present.values()) == 1, present
    survivor = 'one' if present['one'] else 'two'
    absent = 'two' if survivor == 'one' else 'one'
    run('deps', '--verify', '--no-install-tools', '--filter', f'ws/packages/{survivor}')
    failure = run('deps', '--verify', '--no-install-tools', '--filter', f'ws/packages/{absent}',
                  success=False)
    assert 'covers a different member' in failure, failure
    assert sha256(root_lock) == lock_sha, 'concurrent member installs must not rewrite the root lock'

    # A root install must not revive a member's old fingerprint. A dev-only
    # dependency installed by the member is removed by a root install with
    # omit=dev; re-selecting the member must reinstall, not report the earlier
    # member success and skip the restore.
    write('wsomit/package.json', json.dumps({'name': 'wsomit-root', 'private': True,
          'workspaces': ['packages/*']}))
    write('wsomit/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'devDependencies': {'is-odd': '3.0.1'}}))
    write('wsomit/packages/two/package.json', json.dumps({'name': 'two', 'version': '1.0.0',
          'dependencies': {'left-pad': '1.3.0'}}))
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."wsomit".npm]
timeout="2m"
env={npm_config_omit="dev"}

[deps.projects."wsomit/packages/one".npm]
timeout="2m"

[deps.projects."wsomit/packages/two".npm]
timeout="2m"
''')
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsomit')
    omit_lock = root / 'wsomit/package-lock.json'
    assert omit_lock.is_file()
    omit_sha = sha256(omit_lock)
    shutil.rmtree(root / 'wsomit/node_modules', ignore_errors=True)
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsomit/packages/one')
    assert (root / 'wsomit/node_modules/is-odd/package.json').is_file()
    node_require(root / 'wsomit/packages/one', 'is-odd')
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsomit')
    assert not (root / 'wsomit/node_modules/is-odd').exists(), \
        'the omit=dev root install must remove the dev-only dependency'
    node_require(root / 'wsomit/packages/one', 'is-odd', success=False)
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsomit/packages/one')
    assert (root / 'wsomit/node_modules/is-odd/package.json').is_file(), \
        're-selecting the member must restore the dev-only dependency'
    node_require(root / 'wsomit/packages/one', 'is-odd')
    assert sha256(omit_lock) == omit_sha, 'the omit-dev regressions must not rewrite the root lock'

    # A cache written before the install evidence existed has no `npm_scope`.
    # Its root provider hash can still match while the shared tree is
    # member-scoped, because the last install selected only that member. The
    # root entry must not report the root as up to date over the member's tree:
    # it runs npm once, restores the root's own dependencies and records a
    # complete round; only then is the root fresh again.
    write('wsold/package.json', json.dumps({'name': 'wsold-root', 'private': True,
          'workspaces': ['packages/*'], 'dependencies': {'left-pad': '1.3.0'}}))
    write('wsold/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'dependencies': {'is-odd': '3.0.1'}}))
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."wsold".npm]
timeout="2m"

[deps.projects."wsold/packages/one".npm]
timeout="2m"
''')
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsold')
    old_lock = root / 'wsold/package-lock.json'
    assert old_lock.is_file()
    old_sha = sha256(old_lock)

    def state_files():
        return {path: path.read_text() for path in sorted((state / 'cache/deps').glob('*.toml'))}

    before = state_files()
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsold')
    assert (root / 'wsold/node_modules/left-pad/package.json').is_file()
    changed = [path for path, text in state_files().items() if before.get(path) != text]
    assert len(changed) == 1, changed
    root_state = changed[0]
    recorded = root_state.read_text()
    assert '[providers.npm]' in recorded and 'members = ["."]' in recorded, recorded
    # The pre-evidence format kept the root's provider hash and nothing else.
    root_state.write_text(recorded[:recorded.index('[npm_scope]')])
    # The last install before the upgrade selected only the member.
    shutil.rmtree(root / 'wsold/node_modules')
    run('exec', '--no-deps', '--', 'npm', 'ci', '--ignore-scripts', '--offline',
        '--workspace', 'packages/one', cwd=root / 'wsold')
    assert (root / 'wsold/node_modules/is-odd/package.json').is_file()
    assert not (root / 'wsold/node_modules/left-pad').exists()
    assert '[npm_scope]' not in root_state.read_text()
    upgraded = run('deps', '--frozen', '--no-install-tools', '--filter', 'wsold')
    assert 'is up to date' not in upgraded, upgraded
    assert (root / 'wsold/node_modules/left-pad/package.json').is_file(), \
        'the root entry must reinstall over the member-scoped tree'
    node_require(root / 'wsold', 'left-pad')
    assert 'members = ["."]' in root_state.read_text()
    again = run('deps', '--frozen', '--no-install-tools', '--filter', 'wsold')
    assert 'is up to date' in again, again
    assert sha256(old_lock) == old_sha, 'the upgrade reinstall must not rewrite the root lock'

    # npm resolves a relative `npm_config_userconfig` against the directory it
    # runs in. A member selected from the repository root therefore reads the
    # file the relative path reaches from the member directory, not the one it
    # reaches from the osdk process cwd. Both files exist here and say the
    # opposite, so the install policy, the freshness fingerprint and `--verify`
    # must all follow the file npm really reads.
    write('wsrel/package.json', json.dumps({'name': 'wsrel-root', 'private': True,
          'workspaces': ['packages/*']}))
    write('wsrel/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'devDependencies': {'is-odd': '3.0.1'}}))
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."wsrel/packages/one".npm]
timeout="2m"
env={npm_config_userconfig="../policy.npmrc"}
''')
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsrel')
    member = root / 'wsrel/packages/one'
    # `../policy.npmrc` from the member directory, where npm runs.
    member_policy = member.parent / 'policy.npmrc'
    # The same relative path from the launch cwd (the repository root, one
    # level below the temporary directory), where osdk runs: this is the file
    # a policy resolved against the wrong directory would read.
    launch_policy = base / 'policy.npmrc'
    # The member omits devDependencies while the launch-cwd file does not.
    # npm therefore leaves the dev dependency out, and a `--verify` that reads
    # the launch-cwd file reports it as missing.
    launch_policy.write_text('')
    member_policy.write_text('omit=dev\n')
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsrel/packages/one')
    node_require(member, 'is-odd', success=False)
    run('deps', '--verify', '--no-install-tools', '--filter', 'wsrel/packages/one')
    # The file npm reads changes: the member must be reinstalled with the new
    # policy, and verify must expect the same tree npm produced. The file at
    # the launch cwd does not change, so a policy read from there stays fresh.
    member_policy.write_text('')
    switched = run('deps', '--frozen', '--no-install-tools', '--filter', 'wsrel/packages/one')
    assert 'is up to date' not in switched, switched
    node_require(member, 'is-odd')
    run('deps', '--verify', '--no-install-tools', '--filter', 'wsrel/packages/one')
    member_policy.write_text('omit=dev\n')
    switched = run('deps', '--frozen', '--no-install-tools', '--filter', 'wsrel/packages/one')
    assert 'is up to date' not in switched, switched
    node_require(member, 'is-odd', success=False)
    run('deps', '--verify', '--no-install-tools', '--filter', 'wsrel/packages/one')

    # A coordinated install runs one npm command in the ownership root, but a
    # relative `npm_config_userconfig` is resolved from each member's own
    # directory. Two members declaring the same relative value therefore read
    # different files: one keeps devDependencies, the other omits them. No
    # single root command can honor both, so the group must refuse before any
    # `depends` step runs. Different values that reach the same file are one
    # policy and install together.
    write('wsgrp/package.json', json.dumps({'name': 'wsgrp-root', 'private': True,
          'workspaces': ['apps/*', 'packages/*']}))
    for relative in ('apps/one', 'packages/two'):
        write(f'wsgrp/{relative}/package.json', json.dumps({
            'name': relative.rsplit('/', 1)[-1], 'version': '1.0.0',
            'devDependencies': {'is-odd': '3.0.1'}}))
    write('wsgrp/prep/mark.py',
          'import pathlib\npathlib.Path(__file__).with_name("ran.txt").write_text("ran")\n')
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."wsgrp/apps/one".npm]
timeout="2m"
env={npm_config_userconfig="../policy.npmrc"}
depends=["//wsgrp/prep:prep"]

[deps.projects."wsgrp/packages/two".npm]
timeout="2m"
env={npm_config_userconfig="../policy.npmrc"}
depends=["//wsgrp/prep:prep"]

[deps.projects."wsgrp/prep".prep]
run="python3 mark.py"
timeout="2m"
''')
    run('--yes', 'trust', str(root / 'osdk.toml'))
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsgrp')
    group_lock = root / 'wsgrp/package-lock.json'
    assert group_lock.is_file()
    group_sha = sha256(group_lock)
    # `../policy.npmrc` from each member's directory, and from the ownership
    # root, where a coordinated command runs and the same relative value lands
    # one level above it. That file omits devDependencies, so a group command
    # that read it would leave out what the first member's own file keeps.
    one_policy = root / 'wsgrp/apps/policy.npmrc'
    two_policy = root / 'wsgrp/packages/policy.npmrc'
    one_policy.write_text('')
    two_policy.write_text('omit=dev\n')
    (root / 'policy.npmrc').write_text('omit=dev\n')
    one = root / 'wsgrp/apps/one'
    two = root / 'wsgrp/packages/two'
    group_marker = root / 'wsgrp/prep/ran.txt'
    # Alone, the member reads its own file and keeps the dev dependency. The
    # `depends` step is selected by operand, as `--filter` selects members only;
    # a custom `run` step has no frozen guarantee, so these runs are not frozen.
    run('deps', '--no-install-tools', '//wsgrp/apps/one:npm', '//wsgrp/prep:prep')
    assert group_marker.is_file(), 'the single-member install must run its depends step'
    node_require(one, 'is-odd')
    run('deps', '--verify', '--no-install-tools', '--filter', 'wsgrp/apps/one')
    group_marker.unlink()

    def check_member_config_conflict(left, right):
        for order in (('apps/one', 'packages/two'), ('packages/two', 'apps/one')):
            failure = run('deps', '--no-install-tools', '--force',
                          f'//wsgrp/{order[0]}:npm', f'//wsgrp/{order[1]}:npm', '//wsgrp/prep:prep',
                          success=False)
            assert 'npm config location' in failure, failure
            assert str(left.resolve()) in failure, failure
            assert str(right.resolve()) in failure, failure
            assert not group_marker.exists(), 'a conflicting group must fail before its depends steps run'
            node_require(one, 'is-odd')

    check_member_config_conflict(one_policy, two_policy)
    # Repeat with no declared locations. The same relative environment value
    # still names two files and must stop the group before its prerequisite.
    declared = (root / 'osdk.toml').read_text()
    prefix, group = declared.split('[deps.projects."wsgrp/apps/one".npm]')
    location = 'env={npm_config_userconfig="../policy.npmrc"}\n'
    assert group.count(location) == 2
    inherited = prefix + '[deps.projects."wsgrp/apps/one".npm]' + group.replace(location, '')
    write('osdk.toml', inherited)
    run('--yes', 'trust', str(root / 'osdk.toml'))
    # A relative home directory also moves the default user config. Test
    # the successful install as well as the conflict in both operand orders.
    for directory, policy in (('apps', one_policy), ('packages', two_policy)):
        write(f'wsgrp/{directory}/home/.npmrc', policy.read_text())
    write('home/.npmrc', 'omit=dev\n')
    for key in ('NPM_CONFIG_USERCONFIG', 'npm_config_userconfig', 'HOME', 'USERPROFILE'):
        previous = environment.get(key)
        is_home = key in ('HOME', 'USERPROFILE')
        environment[key] = '../home' if is_home else '../policy.npmrc'
        try:
            run('deps', '--force', '--no-install-tools', '//wsgrp/apps/one:npm', '//wsgrp/prep:prep')
            node_require(one, 'is-odd')
            run('deps', '--verify', '--no-install-tools', '--filter', 'wsgrp/apps/one')
            group_marker.unlink()
            if is_home:
                check_member_config_conflict(root / 'wsgrp/apps/home', root / 'wsgrp/packages/home')
            else:
                check_member_config_conflict(one_policy, two_policy)
        finally:
            if previous is None:
                environment.pop(key)
            else:
                environment[key] = previous

    # Different values that reach the same file are one policy: the group
    # installs both members with it, in either order.
    write('osdk.toml', declared.replace(
        '[deps.projects."wsgrp/packages/two".npm]\ntimeout="2m"\n'
        'env={npm_config_userconfig="../policy.npmrc"}',
        '[deps.projects."wsgrp/packages/two".npm]\ntimeout="2m"\n'
        'env={NPM_CONFIG_USERCONFIG="../../apps/./policy.npmrc"}'))
    run('--yes', 'trust', str(root / 'osdk.toml'))
    for order in (('apps/one', 'packages/two'), ('packages/two', 'apps/one')):
        run('deps', '--no-install-tools',
            f'//wsgrp/{order[0]}:npm', f'//wsgrp/{order[1]}:npm', '//wsgrp/prep:prep')
        node_require(one, 'is-odd')
        node_require(two, 'is-odd')
        run('deps', '--verify', '--no-install-tools', '--filter', 'wsgrp/apps/one')
        run('deps', '--verify', '--no-install-tools', '--filter', 'wsgrp/packages/two')
    assert sha256(group_lock) == group_sha, 'the group installs must not rewrite the root lock'

    # A script-disabled root install must not revive a script-enabled member's
    # old success. The member's dependency runs an install script that writes an
    # artifact; the root install replaces the tree without running it, so
    # re-selecting the member must reinstall with scripts and restore it.
    def script_tarball(destination, name, version, scripts):
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            payload = json.dumps({'name': name, 'version': version, 'scripts': scripts}).encode()
            header = tarfile.TarInfo('package/package.json')
            header.size = len(payload)
            archive.addfile(header, io.BytesIO(payload))
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(buffer.getvalue())

    write('wsscript/package.json', json.dumps({'name': 'wsscript-root', 'private': True,
          'workspaces': ['packages/*']}))
    script_tarball(root / 'wsscript/vendor/builder-1.0.0.tgz', 'builder', '1.0.0', {
        'install': "node -e \"require('fs').writeFileSync('built.js','built')\""})
    write('wsscript/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'dependencies': {'builder': 'file:../../vendor/builder-1.0.0.tgz'}}))
    write('wsscript/packages/two/package.json', json.dumps({'name': 'two', 'version': '1.0.0',
          'dependencies': {'left-pad': '1.3.0'}}))
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."wsscript".npm]
timeout="2m"

[deps.projects."wsscript/packages/one".npm]
timeout="2m"
allow_build_from_source=true

[deps.projects."wsscript/packages/two".npm]
timeout="2m"
''')
    run('--yes', 'trust', str(root / 'osdk.toml'))
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsscript')
    script_lock = root / 'wsscript/package-lock.json'
    assert script_lock.is_file()
    script_sha = sha256(script_lock)
    built = root / 'wsscript/node_modules/builder/built.js'
    shutil.rmtree(root / 'wsscript/node_modules', ignore_errors=True)
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsscript/packages/one')
    assert built.is_file(), 'the script-enabled member install must run the install script'
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsscript')
    assert not built.exists(), 'the script-disabled root install must not keep the built artifact'
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsscript/packages/one')
    assert built.is_file(), 're-selecting the member must restore the built artifact'
    assert sha256(script_lock) == script_sha, 'the script regressions must not rewrite the root lock'

    # The inherited NODE_ENV is part of the npm install policy: npm omits
    # devDependencies while NODE_ENV=production. An install done in that
    # environment must not be reused once the variable is unset, and the reverse
    # switch must reinstall too. The member's declared `[deps].env` is empty in
    # every run here, so only the inherited value distinguishes them -- the case
    # the root evidence fingerprint used to miss.
    write('wsenv/package.json', json.dumps({'name': 'wsenv-root', 'private': True,
          'workspaces': ['packages/*']}))
    write('wsenv/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'devDependencies': {'is-odd': '3.0.1'}}))
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."wsenv".npm]
timeout="2m"

[deps.projects."wsenv/packages/one".npm]
timeout="2m"
''')
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsenv')
    env_lock = root / 'wsenv/package-lock.json'
    assert env_lock.is_file()
    env_sha = sha256(env_lock)
    shutil.rmtree(root / 'wsenv/node_modules', ignore_errors=True)
    environment['NODE_ENV'] = 'production'
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsenv/packages/one')
    assert not (root / 'wsenv/node_modules/is-odd').exists(), \
        'NODE_ENV=production must omit the dev-only dependency'
    node_require(root / 'wsenv/packages/one', 'is-odd', success=False)
    # Unsetting it must reinstall, not report the production round as fresh.
    environment.pop('NODE_ENV', None)
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsenv/packages/one')
    assert (root / 'wsenv/node_modules/is-odd/package.json').is_file(), \
        'unsetting NODE_ENV must restore the dev-only dependency'
    node_require(root / 'wsenv/packages/one', 'is-odd')
    # And the reverse switch must reinstall again.
    environment['NODE_ENV'] = 'production'
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsenv/packages/one')
    assert not (root / 'wsenv/node_modules/is-odd').exists(), \
        'setting NODE_ENV=production must remove the dev-only dependency again'
    node_require(root / 'wsenv/packages/one', 'is-odd', success=False)
    environment.pop('NODE_ENV', None)
    assert sha256(env_lock) == env_sha, 'the NODE_ENV regressions must not rewrite the root lock'

    # A member may move the config file npm reads through its declared
    # `[deps].env`. The inherited userconfig omits dev; the member points at an
    # empty file instead, so the effective policy keeps devDependencies. Verify
    # must apply the same priority: a tree installed with the inherited config
    # is missing the dev dependency and must fail, and the member's own install
    # (which uses the declared config) must restore it and pass.
    write('wsrc/package.json', json.dumps({'name': 'wsrc-root', 'private': True,
          'workspaces': ['packages/*']}))
    write('wsrc/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'devDependencies': {'is-odd': '3.0.1'}}))
    inherited_rc = base / 'wsrc-inherited.npmrc'
    inherited_rc.write_text('omit=dev\n')
    declared_rc = base / 'wsrc-declared.npmrc'
    declared_rc.write_text('')
    write('osdk.toml', (root / 'osdk.toml').read_text() + f'''
[deps.projects."wsrc".npm]
timeout="2m"

[deps.projects."wsrc/packages/one".npm]
timeout="2m"
env={{npm_config_userconfig="{declared_rc}"}}
''')
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wsrc')
    rc_lock = root / 'wsrc/package-lock.json'
    assert rc_lock.is_file()
    rc_sha = sha256(rc_lock)
    shutil.rmtree(root / 'wsrc/node_modules', ignore_errors=True)
    environment['npm_config_userconfig'] = str(inherited_rc)
    # The inherited config omits dev, so the direct install leaves it out.
    run('exec', '--no-deps', '--', 'npm', 'ci', '--workspace=packages/one',
        '--ignore-scripts', '--offline', cwd=root / 'wsrc')
    assert not (root / 'wsrc/node_modules/is-odd').exists(), \
        'the inherited userconfig must omit the dev-only dependency'
    node_require(root / 'wsrc/packages/one', 'is-odd', success=False)
    # Verify reads the declared config, so the missing dev dependency fails
    # instead of being skipped as "omitted anyway".
    failure = run('deps', '--verify', '--no-install-tools', '--filter',
                  'wsrc/packages/one', success=False)
    assert 'node_modules/is-odd is missing' in failure, failure
    # The member install uses the same declared config and restores dev.
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsrc/packages/one')
    assert (root / 'wsrc/node_modules/is-odd/package.json').is_file(), \
        'the declared userconfig must keep the dev-only dependency'
    node_require(root / 'wsrc/packages/one', 'is-odd')
    run('deps', '--verify', '--no-install-tools', '--filter', 'wsrc/packages/one')
    environment.pop('npm_config_userconfig', None)
    assert sha256(rc_lock) == rc_sha, 'the userconfig regressions must not rewrite the root lock'

    # npm reads npm_config_* case-insensitively, so an inherited uppercase
    # NPM_CONFIG_USERCONFIG and the member's declared lowercase
    # npm_config_userconfig are the same setting. The declared value must win:
    # walking the merged environment in map order used to pick the inherited
    # spelling, so verify read the omitting config and skipped the missing dev
    # dependency. Repeat the whole cycle with the inherited key uppercased.
    environment['NPM_CONFIG_USERCONFIG'] = str(inherited_rc)
    run('exec', '--no-deps', '--', 'npm', 'ci', '--workspace=packages/one',
        '--ignore-scripts', '--offline', cwd=root / 'wsrc')
    assert not (root / 'wsrc/node_modules/is-odd').exists(), \
        'the inherited uppercase userconfig must omit the dev-only dependency'
    failure = run('deps', '--verify', '--no-install-tools', '--filter',
                  'wsrc/packages/one', success=False)
    assert 'node_modules/is-odd is missing' in failure, failure
    run('deps', '--frozen', '--no-install-tools', '--filter', 'wsrc/packages/one')
    assert (root / 'wsrc/node_modules/is-odd/package.json').is_file(), \
        'the declared lowercase userconfig must beat the inherited uppercase one'
    node_require(root / 'wsrc/packages/one', 'is-odd')
    run('deps', '--verify', '--no-install-tools', '--filter', 'wsrc/packages/one')
    environment.pop('NPM_CONFIG_USERCONFIG', None)
    assert sha256(rc_lock) == rc_sha, 'the userconfig alias regressions must not rewrite the root lock'

    # After moving the checkout, the state cache keyed by the old absolute
    # ownership root is gone. Verify must fall back to the current lock and the
    # member's own declared dependencies: the member no longer installed fails,
    # the member still installed passes.
    move_src = base / 'move-src'
    move_src.mkdir()

    def write_move(directory, relative, text):
        path = directory / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    write_move(move_src, 'osdk.toml', '[tools]\nnode="24.19.0"\n' + ''.join(
        f'[deps.projects."{path}".npm]\ntimeout="2m"\n'
        for path in ('ws', 'ws/packages/one', 'ws/packages/two')))
    write_move(move_src, 'ws/package.json', json.dumps({'name': 'move-root', 'private': True,
               'workspaces': ['packages/*']}))
    write_move(move_src, 'ws/packages/one/package.json', json.dumps({'name': 'one',
               'version': '1.0.0', 'dependencies': {'is-number': '7.0.0', 'is-odd': '3.0.1'}}))
    write_move(move_src, 'ws/packages/two/package.json', json.dumps({'name': 'two',
               'version': '1.0.0', 'dependencies': {'left-pad': '1.3.0'}}))
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=move_src / 'ws')
    shutil.rmtree(move_src / 'ws/node_modules', ignore_errors=True)
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/one', cwd=move_src)
    node_require(move_src / 'ws/packages/one', 'is-odd')
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/two', cwd=move_src)
    node_require(move_src / 'ws/packages/two', 'left-pad')
    node_require(move_src / 'ws/packages/one', 'is-odd', success=False)
    move_dst = base / 'move-dst'
    shutil.move(str(move_src), str(move_dst))
    node_require(move_dst / 'ws/packages/one', 'is-odd', success=False)
    node_require(move_dst / 'ws/packages/two', 'left-pad')
    failure = run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/one',
                  cwd=move_dst, success=False)
    assert 'member dependencies' in failure, failure
    run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/two', cwd=move_dst)

    # Two members depending on the same name at different versions are distinct
    # locations in the workspace lock. Installing the sibling replaces the
    # nested copy; after a move, verify must fail the member whose copy is gone
    # and pass the member whose version is installed, not match by name alone.
    def make_same_tarball(destination, name, version):
        payload = json.dumps({'name': name, 'version': version}).encode()
        header = tarfile.TarInfo('package/package.json')
        header.size = len(payload)
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            archive.addfile(header, io.BytesIO(payload))
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(buffer.getvalue())

    same_src = base / 'same-name-src'
    same_src.mkdir()

    def write_same(relative, text):
        path = same_src / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    make_same_tarball(same_src / 'ws/vendor/shared-1.0.0.tgz', 'shared', '1.0.0')
    make_same_tarball(same_src / 'ws/vendor/shared-2.0.0.tgz', 'shared', '2.0.0')
    write_same('osdk.toml', '[tools]\nnode="24.19.0"\n' + ''.join(
        f'[deps.projects."{path}".npm]\ntimeout="2m"\n'
        for path in ('ws', 'ws/packages/a-two', 'ws/packages/z-one')))
    write_same('ws/package.json', json.dumps({'name': 'same-root', 'private': True,
               'workspaces': ['packages/*']}))
    write_same('ws/packages/a-two/package.json', json.dumps(
        {'name': 'a-two', 'version': '1.0.0',
         'dependencies': {'shared': 'file:../../vendor/shared-1.0.0.tgz'}}))
    write_same('ws/packages/z-one/package.json', json.dumps(
        {'name': 'z-one', 'version': '1.0.0',
         'dependencies': {'shared': 'file:../../vendor/shared-2.0.0.tgz'}}))
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=same_src / 'ws')
    same_lock = same_src / 'ws/package-lock.json'
    same_lock_sha = sha256(same_lock)
    same_lock_packages = json.loads(same_lock.read_text())['packages']
    assert 'packages/z-one/node_modules/shared' in same_lock_packages, same_lock_packages
    shutil.rmtree(same_src / 'ws/node_modules', ignore_errors=True)
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/z-one', cwd=same_src)
    assert '2.0.0' in run('exec', '--no-deps', '--', 'node', '-e',
                          'process.stdout.write(require("shared/package.json").version)',
                          cwd=same_src / 'ws/packages/z-one')
    run('deps', '--frozen', '--no-install-tools', '--filter', 'ws/packages/a-two', cwd=same_src)
    # The sibling install replaced z-one's nested copy; Node now resolves the
    # hoisted 1.0.0 from z-one too.
    assert '1.0.0' in run('exec', '--no-deps', '--', 'node', '-e',
                          'process.stdout.write(require("shared/package.json").version)',
                          cwd=same_src / 'ws/packages/z-one')
    assert '1.0.0' in run('exec', '--no-deps', '--', 'node', '-e',
                          'process.stdout.write(require("shared/package.json").version)',
                          cwd=same_src / 'ws/packages/a-two')
    assert sha256(same_lock) == same_lock_sha, 'the same-name installs must not rewrite the root lock'
    same_dst = base / 'same-name-dst'
    shutil.move(str(same_src), str(same_dst))
    failure = run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/z-one',
                  cwd=same_dst, success=False)
    assert 'packages/z-one/node_modules/shared is missing' in failure, failure
    run('deps', '--verify', '--no-install-tools', '--filter', 'ws/packages/a-two', cwd=same_dst)

    # A coordinated npm install must wait for every selected member's external
    # `depends` steps: `two` needs a tarball that `prepare` generates.
    def make_package_tarball(destination, name, version):
        payload = json.dumps({'name': name, 'version': version}).encode()
        header = tarfile.TarInfo('package/package.json')
        header.size = len(payload)
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            archive.addfile(header, io.BytesIO(payload))
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(buffer.getvalue())

    write('depends/package.json', json.dumps({'name': 'depends-root', 'private': True,
          'workspaces': ['packages/*']}))
    write('depends/packages/one/package.json', json.dumps({'name': 'one', 'version': '1.0.0',
          'dependencies': {'is-number': '7.0.0'}}))
    write('depends/packages/two/package.json', json.dumps({'name': 'two', 'version': '1.0.0',
          'dependencies': {'local-dep': 'file:../../generated/local-dep-1.0.0.tgz'}}))
    write('depends/prep/prepare.py',
          'import pathlib, shutil\n'
          'here = pathlib.Path(__file__).resolve().parent\n'
          'out = here.parent / "generated"\n'
          'out.mkdir(exist_ok=True)\n'
          'shutil.copy2(here / "template.tgz", out / "local-dep-1.0.0.tgz")\n')
    make_package_tarball(root / 'depends/prep/template.tgz', 'local-dep', '1.0.0')
    generated = root / 'depends/generated/local-dep-1.0.0.tgz'
    generated.parent.mkdir(parents=True, exist_ok=True)
    # Byte-identical to the template: the lock records this tarball's
    # integrity, so the file `prepare` regenerates must hash the same.
    shutil.copy2(root / 'depends/prep/template.tgz', generated)
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'depends')
    depends_lock = root / 'depends/package-lock.json'
    assert depends_lock.is_file()
    depends_sha = sha256(depends_lock)
    # Remove the generated input so installing `two` before `prepare` fails.
    generated.unlink()
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[deps.projects."depends/packages/one".npm]
timeout="2m"

[deps.projects."depends/packages/two".npm]
timeout="2m"
depends=["//depends/prep:prepare"]

[deps.projects."depends/prep".prepare]
run="python3 prepare.py"
timeout="2m"

[deps.projects."wspol/packages/one".npm]
timeout="2m"
allow_build_from_source=true
depends=["//wspol/prep:prep"]

[deps.projects."wspol/packages/two".npm]
timeout="2m"
depends=["//wspol/prep:prep"]

[deps.projects."wspol/prep".prep]
run="python3 mark.py"
timeout="2m"
''')
    # The custom `run` line is exactly the kind of config that needs trust; the
    # coordinated install must wait for it like any other `depends` step.
    run('--yes', 'trust', str(root / 'osdk.toml'))
    ordered = run('deps', '//depends/packages/one:npm', '//depends/packages/two:npm',
                  '//depends/prep:prepare', '--no-install-tools')
    assert ordered.index('custom command prepare') < ordered.index('npm ci --ignore-scripts'), ordered
    assert generated.is_file(), 'prepare must run before the coordinated npm install'
    assert (root / 'depends/node_modules/local-dep/package.json').is_file(), ordered
    assert (root / 'depends/node_modules/is-number/package.json').is_file(), ordered
    assert sha256(depends_lock) == depends_sha, 'the coordinated install must not rewrite the root lock'

    # Members of one root that disagree on build-script permission cannot be
    # installed by one command: taking the first member's flag would run the
    # script of a member that explicitly disabled it. Each single-member install
    # keeps its own policy; selecting both, in either order, must refuse.
    write('wspol/package.json', json.dumps({'name': 'wspol-root', 'private': True,
          'workspaces': ['packages/*']}))
    for name in ('one', 'two'):
        write(f'wspol/packages/{name}/package.json', json.dumps({
            'name': name, 'version': '1.0.0',
            'scripts': {'install': f'node -e "require(\'fs\').writeFileSync(\'built.txt\', \'{name}\')"'}}))
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wspol')
    wspol_lock = root / 'wspol/package-lock.json'
    assert wspol_lock.is_file()
    wspol_sha = sha256(wspol_lock)
    # `two` forbids scripts: its single install must not run its own script.
    output = run('deps', '--frozen', '--no-install-tools', '--force',
                 '--filter', 'wspol/packages/two')
    assert 'npm ci --ignore-scripts' in output, output
    assert not (root / 'wspol/packages/two/built.txt').exists(), output
    # `one` allows scripts: its single install runs without the flag.
    output = run('deps', '--frozen', '--no-install-tools', '--force',
                 '--filter', 'wspol/packages/one')
    assert 'npm ci' in output and 'npm ci --ignore-scripts' not in output, output
    assert (root / 'wspol/packages/one/built.txt').is_file(), output
    assert not (root / 'wspol/packages/two/built.txt').exists(), output
    # A `depends` step selected with the conflicting group must not run either:
    # the settings are validated before any unit executes.
    write('wspol/prep/mark.py',
          'import pathlib\npathlib.Path(__file__).with_name("ran.txt").write_text("ran")\n')
    marker = root / 'wspol/prep/ran.txt'
    marker.unlink(missing_ok=True)
    # Prove the marker step itself runs, so its absence below means the conflict
    # was rejected before `depends`, not that the probe was broken.
    run('deps', '//wspol/prep:prep', '--no-install-tools')
    assert marker.is_file(), 'the marker step must run when selected on its own'
    marker.unlink()
    for order in (('one', 'two'), ('two', 'one')):
        failure = run('deps', '--frozen', '--no-install-tools', '--force',
                      '--filter', f'wspol/packages/{order[0]}',
                      '--filter', f'wspol/packages/{order[1]}', success=False)
        assert 'disagree on' in failure, failure
        assert 'allow_build_from_source' in failure, failure
        assert not (root / 'wspol/packages/two/built.txt').exists(), failure
    failure = run('deps', '//wspol/packages/one:npm', '//wspol/packages/two:npm',
                  '//wspol/prep:prep', '--no-install-tools', '--force', success=False)
    assert 'disagree on' in failure, failure
    assert not marker.exists(), 'a conflicting group must fail before its depends steps run'
    assert sha256(wspol_lock) == wspol_sha, 'refused installs must not rewrite the root lock'

    # A member's native `.nvmrc` resolves into its own tool request, not the
    # declared tool config: one coordinated `npm ci` runs a single Node for the
    # whole group, so members that resolve different runtimes must be refused
    # instead of installing the first member's Node for the second.
    write('wstool/package.json', json.dumps({'name': 'wstool-root', 'private': True,
          'workspaces': ['packages/*']}))
    for name, node in (('one', '24.19.0'), ('two', '22.14.0')):
        write(f'wstool/packages/{name}/package.json', json.dumps({
            'name': name, 'version': '1.0.0', 'dependencies': {'is-number': '7.0.0'}}))
        write(f'wstool/packages/{name}/.nvmrc', node + '\n')
    write('osdk.toml', (root / 'osdk.toml').read_text() + '''
[settings.precedence]
tools="native"

[deps.projects."wstool/packages/one".npm]
timeout="2m"
allow_build_from_source=true

[deps.projects."wstool/packages/two".npm]
timeout="2m"
allow_build_from_source=true
''')
    run('--yes', 'trust', str(root / 'osdk.toml'))
    run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
        '--ignore-scripts', '--offline', cwd=root / 'wstool')
    wstool_lock = root / 'wstool/package-lock.json'
    assert wstool_lock.is_file()
    wstool_sha = sha256(wstool_lock)
    # A single member keeps its own runtime: `two` requires an uninstalled Node
    # version, so `--no-install-tools` fails rather than quietly using `one`'s.
    failure = run('deps', '--frozen', '--no-install-tools', '--force',
                  '--filter', 'wstool/packages/two', success=False)
    assert '22.14.0' in failure, failure
    # Selecting both in either order must refuse before any install runs.
    for order in (('one', 'two'), ('two', 'one')):
        failure = run('deps', '--frozen', '--no-install-tools', '--force',
                      '--filter', f'wstool/packages/{order[0]}',
                      '--filter', f'wstool/packages/{order[1]}', success=False)
        assert 'disagree on' in failure, failure
        assert 'resolved tools' in failure, failure
        assert not (root / 'wstool/node_modules').exists(), failure
    assert sha256(wstool_lock) == wstool_sha, 'refused installs must not rewrite the root lock'

    # A controlled loopback registry proves the two member installs do not
    # overlap inside `npm ci`. It serves `alpha` (needed by member `one`) and
    # `beta` (needed by member `two`); the alpha tarball is held until the test
    # releases it, so a beta request while alpha is held would mean the second
    # install ran before the first left the shared root lock.
    def npm_tarball_bytes(name, version):
        files = {
            'package/package.json': json.dumps({'name': name, 'version': version}).encode(),
            'package/index.js': f'module.exports = "{name}"\n'.encode(),
        }
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            for path, data in files.items():
                header = tarfile.TarInfo(path)
                header.size = len(data)
                archive.addfile(header, io.BytesIO(data))
        return buffer.getvalue()

    tarballs = {'alpha': npm_tarball_bytes('alpha', '1.0.0'),
                'beta': npm_tarball_bytes('beta', '1.0.0')}
    alpha_started = threading.Event()
    release_alpha = threading.Event()
    beta_requested = threading.Event()
    gate_enabled = threading.Event()
    request_log = []
    log_lock = threading.Lock()
    server = ThreadingHTTPServer(('127.0.0.1', 0), BaseHTTPRequestHandler)
    port = server.server_address[1]

    class Registry(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def _send(self, body, content_type='application/json'):
            self.send_response(200)
            self.send_header('Content-Type', content_type)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            path = self.path.split('?')[0]
            name = path.strip('/')
            if name in tarballs:
                blob = tarballs[name]
                dist = {
                    'tarball': f'http://127.0.0.1:{port}/{name}/-/{name}-1.0.0.tgz',
                    'shasum': hashlib.sha1(blob).hexdigest(),
                    'integrity': 'sha512-' + base64.b64encode(hashlib.sha512(blob).digest()).decode(),
                }
                self._send(json.dumps({'name': name, 'dist-tags': {'latest': '1.0.0'},
                                       'versions': {'1.0.0': {
                                           'name': name, 'version': '1.0.0',
                                           'dist': dist}}}).encode())
                return
            for name, blob in tarballs.items():
                if path == f'/{name}/-/{name}-1.0.0.tgz':
                    start = time.monotonic()
                    if gate_enabled.is_set() and name == 'alpha':
                        alpha_started.set()
                        release_alpha.wait(120)
                    if gate_enabled.is_set() and name == 'beta':
                        beta_requested.set()
                    with log_lock:
                        request_log.append((name, start, time.monotonic()))
                    self._send(blob, 'application/octet-stream')
                    return
            self.send_response(404)
            self.end_headers()

        def do_POST(self):
            length = int(self.headers.get('Content-Length') or 0)
            self.rfile.read(length)
            self._send(b'{}')

    server.RequestHandlerClass = Registry
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    saved_registry = environment.get('npm_config_registry')
    environment['npm_config_registry'] = f'http://127.0.0.1:{port}/'
    try:
        write('wsconc/package.json', json.dumps({'name': 'wsconc-root', 'private': True,
              'workspaces': ['packages/*']}))
        write('wsconc/packages/one/package.json', json.dumps(
            {'name': 'one', 'version': '1.0.0', 'dependencies': {'alpha': '1.0.0'}}))
        write('wsconc/packages/two/package.json', json.dumps(
            {'name': 'two', 'version': '1.0.0', 'dependencies': {'beta': '1.0.0'}}))
        run('exec', '--no-deps', '--', 'npm', 'install', '--package-lock-only',
            '--ignore-scripts', '--no-audit', '--no-fund', cwd=root / 'wsconc')
        conc_lock = root / 'wsconc/package-lock.json'
        assert conc_lock.is_file()
        conc_sha = sha256(conc_lock)
        # Drop anything lock generation observed, then gate the real installs.
        request_log.clear()
        alpha_started.clear()
        beta_requested.clear()
        gate_enabled.set()
        first_argv = [str(binary), 'deps', '--frozen', '--no-install-tools', '--force',
                      '--filter', 'wsconc/packages/one']
        second_argv = [str(binary), 'deps', '--frozen', '--no-install-tools', '--force',
                       '--filter', 'wsconc/packages/two']
        first = spawn('gated-one', first_argv, root)
        second = None
        try:
            assert alpha_started.wait(120), 'the first member install never reached the registry'
            second = spawn('gated-two', second_argv, root)
            time.sleep(2.0)
            assert not beta_requested.is_set(), \
                'the second member install ran while the first was still inside npm ci'
            release_alpha.set()
            first_output, first_rc = finish(first, 600)
            assert first_rc == 0, first_output
            second_output, second_rc = finish(second, 600)
            assert second_rc == 0, second_output
        finally:
            release_alpha.set()
            finish_all([first, second], 0)
        gate_enabled.clear()
        alpha = [entry for entry in request_log if entry[0] == 'alpha'][0]
        beta = [entry for entry in request_log if entry[0] == 'beta'][0]
        assert alpha[2] <= beta[1], request_log
        assert (root / 'wsconc/node_modules/beta/package.json').is_file()
        assert not (root / 'wsconc/node_modules/alpha').exists()
        node_require(root / 'wsconc/packages/two', 'beta')
        node_require(root / 'wsconc/packages/one', 'alpha', success=False)
        run('deps', '--verify', '--no-install-tools', '--filter', 'wsconc/packages/two')
        failure = run('deps', '--verify', '--no-install-tools', '--filter',
                      'wsconc/packages/one', success=False)
        assert 'covers a different member' in failure, failure
        assert sha256(conc_lock) == conc_sha, \
            'serialized member installs must not rewrite the root lock'
    finally:
        release_alpha.set()
        gate_enabled.clear()
        server.shutdown()
        server.server_close()
        thread.join(timeout=10)
        if saved_registry is None:
            environment.pop('npm_config_registry', None)
        else:
            environment['npm_config_registry'] = saved_registry

    # Success records the full native shared coverage, not only the selected root.
    coverage = '\n'.join(path.read_text() for path in (state / 'cache/deps').glob('*.toml'))
    assert 'coverage' in coverage and 'js/packages/a' in coverage and 'py/packages/b' in coverage
    print('PASS: actual installs, shared coverage, freshness, filters, auto/disable, '
          'inheritance, locked/offline failures, npm workspace root locks', flush=True)
