# Project tasks

Declare project commands under `[tasks]` in `osdk.toml` and run them with
`osdk run <name>`. The goal is to cover what most Makefiles and npm scripts are
used for: tasks are phony by default so there is no `.PHONY`, prerequisites run
in topological order, and osdk injects the tool versions the project declared.

## Repository PyPI source integration check

In a Linux one-sdk checkout, `osdk task list` exposes `pypi-native-install`. It runs
`build` first, then real pip/uv installations against isolated loopback TLS indexes.
It requires openssl, Python with venv/pip, and real uv (CI pins 0.13.1), without
installing anything into the user's SDK state.

```sh
osdk run pypi-native-install -- --python /path/to/python3 --uv /path/to/uv
```

For a custom `CARGO_TARGET_DIR`, also pass `--osdk /path/to/current/debug/osdk`.
`--report /path/to/result.json` saves request counts and artifact evidence. A dedicated
Linux CI job runs the task; the generic `ci` task does not silently skip it when its
prerequisites are unavailable.

## The simplest form

```toml
[tasks]
build = "cargo build --release"
test = "cargo test"
```

```
osdk run build
```

This tier covers most cases, and most tasks in most projects should stay here.

## Several commands

```toml
[tasks.ci]
run = [
  "cargo fmt --check",
  "cargo clippy -- -D warnings",
  "cargo test",
]
```

**Entries run in order and the task stops at the first failure**; later commands
do not run. That is what chaining with `&&` would give you, without depending on
any shell syntax, so it behaves identically on Windows and Unix.

### Why not `&`

`&` means three different things depending on the shell, so one config would do
two different things on two platforms — and neither would report anything:

| shell | what `a & b` means |
| --- | --- |
| Unix `sh` | background a, start b immediately (concurrent) |
| Windows `cmd` | run a, then b, **unconditionally** — a's failure is swallowed |
| PowerShell 7 | a trailing `&` backgrounds a job |
| PowerShell 5.1 | parse error |

So "keep going" and "run in parallel" each get their own spelling.

### Keep going after a failure

```toml
[tasks.ci]
run = [
  { cmd = "cargo clippy -- -D warnings", ignore_error = true },
  "cargo test",
]
```

A tolerated failure does not fail the task, but it **does print a warning** —
tolerated is not the same as unnoticed.

### Run in parallel

Grouped tasks keep their own dependencies, nested groups, timeouts, freshness,
and teardown. Shared prerequisites run once. If a prerequisite fails, its
consumers are skipped and independent members can still finish. Independent
branches run concurrently (up to eight workers per group). Overlapping nested
graphs run in order to avoid duplicates.

A `wait_for` between branches also orders the enclosing tasks, including
their prerequisites and nested `run` or `run_post` groups. Steps within a task
keep their declared order. A target outside the group and its dependencies
does not force the group to run serially.

```toml
[tasks.check]
run = [
  "cargo fmt --check",
  { tasks = ["clippy", "test", "doc"] },
  "echo all-green",
]
```

The tasks inside `{ tasks = [...] }` run together, and the next step waits for
**all** of them. osdk waits and collects their exit codes, stopping at the first
failure — precisely what `&` cannot do, since a backgrounded process is never
reaped and its failure is silently dropped.

## Dependencies

```toml
[tasks.build]
run = "cargo build"
depends = ["fetch-deps"]
```

Prerequisites run first, and a shared one runs only once. **Order among
prerequisites is not guaranteed**: when you really need "A first, then B and C
together", express it with `run` steps as above rather than stacking `depends`.

A dependency cycle is reported before any command runs, with the path:

```
error: task dependency cycle: a -> b -> a
```

A misspelled name in `depends` is caught the same way, rather than surfacing
halfway through a pipeline that already had effects.

## Tool dependencies

Tasks do not infer tools from shell text. Declare the `[tools]` keys they need:

```toml
[tools]
node = "24"
"npm:eslint" = { version = "9", lazy = true }

[tasks.lint]
run = "eslint ."
tools = ["node", "npm:eslint"]
```

Before any command in the selected task graph starts, `osdk run` validates all
of these references and installs only the missing tools. Dependencies reached
through `depends`, parallel `{ tasks = [...] }` steps, and `run_post` are included.
A task requirement is explicit enough to include a `lazy = true` tool; it does
not change the behavior of a later bare `osdk install`.

Every item must be a key from the active `[tools]` configuration, not an ad-hoc
`tool@version` request. The current-platform lock supplies its exact replay
request when present; otherwise osdk resolves the configured version and options.
An unknown or
platform-excluded key fails before installation or task execution begins.
`--no-deps` only disables automatic `[deps]` materialization; it does not ignore
the task's own `tools` requirements.

## The third tier: script files

Somewhere around twenty lines a script outgrows a TOML string: the editor stops
highlighting it, the linter stops seeing it, and the escaping costs more than
the braces save. Move it into `osdk-tasks/`:

```
osdk-tasks/
  build.ps1          -> osdk run build
  test/units.ps1     -> osdk run test:units
  test/_default.ps1  -> osdk run test
```

The filename without its extension is the task name, directories become `:`
namespaces, and `_default` names the directory itself. A script can also be
pointed at explicitly:

```toml
[tasks.release]
description = "Cut a release"
file = "scripts/release.ps1"
```

`file` resolves against **the config file that declared it**, not the merged
root -- otherwise a relative path in a global config would point into whichever
project happens to be current rather than at its own directory.

A `.lua` file is special: osdk evaluates it with exactly the same embedded Lua
runtime as `lua = """..."""` instead of asking the operating system to launch it.
It therefore needs no system Lua installation, shebang, or executable bit, and
inherits the same task directory, environment, arguments, host API, and timeout:

```toml
[tasks.generate]
file = "scripts/generate.lua"
```

`.lua` files discovered in the default `osdk-tasks/` / `.osdk-tasks/`
directories use the same behavior.

### Metadata in the script header

A script declares its own description and dependencies in comments, without
going back to the TOML:

```powershell
#OSDK description="Build the release artifacts"
#OSDK depends=fetch, lint
```

Parsing stops at the first non-comment line, so the header has to be at the top
-- buried in the middle is somewhere nobody would look for it.

### Using a different directory

```toml
[task]
includes = ["tools/tasks"]
```

This **replaces** the defaults rather than adding to them: a project that moves
its scripts rarely wants the old directories still searched, and keeping them
silently would resurrect the very tasks the move meant to retire.

### Windows visibility

NTFS has no execute bit, so the rule is: **the extension is one of
`exe/bat/cmd/com/ps1/vbs`, or the file starts with a shebang**. Either will do.
A file with neither works on Linux and macOS and cannot be launched on Windows.

Such a task still appears in `osdk task list` with the reason attached rather
than vanishing -- a task that simply disappears sends you back to check the
spelling, and the actual fix (add an extension or a shebang) is not guessable
from an absence.

The cross-platform idiom is a same-name pair: `build` (with a shebang) beside
`build.ps1`. Windows takes the latter, everything else the former, and the task
is called `build` either way.

### Which PowerShell runs a `.ps1`

`cmd` cannot launch a `.ps1` directly, so such a script always goes through
PowerShell. The choice is made at run time: **`pwsh` (7+) when it is on PATH,
falling back to the bundled `powershell` (5.1) when it is not.**

This is not optional politeness. PowerShell 7 is a separate download on Windows,
and a fresh install has only 5.1 — hardcoding `pwsh` makes every `.ps1` task
fail there with a bare "program not found".

Both accept `-File`, so the rest of the command line is identical. If a script
needs syntax only 7 has, check `$PSVersionTable.PSVersion` inside it.

### Interaction with the shell hook

A task's environment is injected by osdk directly, so the activation snippet for
all four shells **stands down** when it sees `OSDK_TASK`. Otherwise the profile
hook would re-derive the environment from the config inside the task, discarding
the task's own `env` and any tool it had just installed.

Standing down only applies inside the task's project (`OSDK_TASK_ROOT`).
Everything the task starts inherits these variables, and some of it outlives the
task: an editor it opened, tmux, an interactive shell. When such a shell `cd`s
out of the project, the hook drops the `OSDK_TASK*` variables and activates as
usual, instead of never activating again in any directory.

A task starts with the inherited PATH and removes the segment inserted by an
outer activation, as do `osdk exec` without `--tool` and `osdk env` in dotenv
or JSON format. Existing entries, including persistent shims and a venv you
added after activation, retain their order and repetitions.
If Zsh's PATH was already unique before activation, the inherited PATH also
restores directories activation temporarily moved forward.
An osdk command launched by a task or by `osdk exec` uses that restored PATH
as its base, including after changing directories.
Deduplication enabled after activation or inheritance is subject to
[the shell activation limitation](../basics/shell).

## The fourth tier: embedded Lua

The first three tiers cover the vast majority of tasks. When you genuinely need
**conditionals, loops that generate work, or cross-platform path arithmetic**,
use `lua`:

```toml
[tasks.sync]
lua = """
for _, package in ipairs(argv) do
  local code = run("cargo", "test", "-p", package)
  if code ~= 0 then return code end
end
return 0
"""
```

The field is `lua` rather than `run` so the tier is visible at a glance, and a
task setting both is **rejected** instead of leaving the runner to guess which
one you meant.

Returning nil or true succeeds, a number becomes the exit code, and
`return false` counts as failure. Raising an error fails the task with that
message.

Task code executes as a Lua chunk. A single call such as `write("out", "ok")`
does not implicitly return its result; use an explicit `return` for an exit code.

### Available API

| | |
| --- | --- |
| `osdk.sh(cmd)` | Run through the platform shell, **returning an exit code** rather than throwing |
| `osdk.run(prog, ...)` | Exec directly; each argument stays separate, no shell |
| `osdk.exec(prog, ...)` | Exec directly and capture output, returning a result table |
| `osdk.path.join(...)` | Join with the host separator |
| `osdk.path.exists(p)` | Whether a path exists |
| `osdk.path.is_file/is_dir/is_absolute(p)` | Inspect the path kind |
| `osdk.path.parent/basename/extension(p)` | Split a path, returning nil when that part is absent |
| `osdk.path.absolute(p)` / `.relative(target, base?)` | Lexical absolute/relative paths; files need not exist |
| `osdk.fs.mkdir/read/write/copy/move/remove/glob` | Cross-platform filesystem operations |
| `osdk.which(program)` | Resolve an executable on the task PATH, or nil |
| `osdk.json.decode/encode` | Convert JSON and Lua values; `encode(value, true)` pretty-prints |
| `osdk.toml.decode/encode` | Convert TOML and Lua values |
| `osdk.env(name)` | Read an environment variable, nil when unset |
| `osdk.platform.os` / `.windows` / `.arch` | Platform facts |
| `osdk.project_root` / `osdk.dir` / `osdk.task` | Location and identity |
| `osdk.args.<name>` / `osdk.argv` | Declared arguments and the leftovers |

The common names are also available directly as globals: `run`, `sh`, `exec`,
`which`, `env`, `join`, `exists`, `mkdir`, `read`, `write`, `copy`, `move`,
`remove`, `glob`, `root`, `dir`, `task`, `args`, `argv`, and `platform`. The
short tables `path` and `fs` are available too. Small tasks therefore need no
repeated `osdk.` prefix. The explicit `osdk.*` spellings remain stable for
scripts that want collision-resistant names.

Prefer `osdk.run` when building a command from data: each argument becomes one
argv entry, so a value with spaces or metacharacters cannot split or be
reinterpreted. `osdk.sh` suits a fixed one-liner.
Relative paths resolve from the task's `dir` (the project root by default).
`osdk.run` and `osdk.sh` inherit the task environment, obey `timeout`, and
terminate the whole child process tree on expiry just like ordinary task steps.

Use `exec` when output is data rather than a live log. The short form is just
an argv list:

```lua
local result = exec("git", "rev-parse", "HEAD")
if not result.success then
  print(result.stderr)
  return result.code
end
print(result.stdout)
```

The result has `code`, `success`, `stdout`, `stderr`, `stdout_truncated`, and
`stderr_truncated`. Each output stream retains at most 4 MiB while continuing
to drain the pipe, so a verbose child cannot deadlock; use `run` for unbounded
streaming logs.

The table form adds options. Positional entries, `argv = {...}`, and
`command = "..."` are three mutually exclusive ways to specify the command:

```lua
local result = exec {
  "tool", "--format", "json",
  cwd = "packages/app",           -- relative to the task dir
  env = { MODE = "release" },     -- overrides the task environment
  stdin = "input\n",
  check = true,                    -- raise on a non-zero exit
}

local piped = exec { command = "tool-a | tool-b" }
```

### Cross-platform files and paths

Common file operations no longer need separate Windows and Unix commands:

```lua
local out = join(root, "dist", platform.os)
mkdir(out)
write(join(out, "version.txt"), "1.2.3\n")
copy("assets", join(out, "assets"))       -- a file or a whole directory

for _, file in ipairs(glob("src/**/*.lua")) do
  print(relative(file, root))
end
```

`read` and `write` accept the raw bytes of a Lua string rather than requiring
UTF-8. `write`, `copy`, and `move` create destination parents. `remove` deletes
a file or a whole directory and returns false when it was already absent.
`move` uses the native rename operation, so source and destination must be on
the same filesystem. `glob` patterns are relative to the task `dir` and return
sorted absolute paths. Directory copies preserve symbolic links; on Windows,
creating those links still depends on the host's symlink permissions.

### JSON and TOML

`json` and `toml` are top-level short tables, so the common form does not need
`osdk.json` or `osdk.toml`:

```lua
local package = json.decode(read("package.json"))
package.private = true
write("package.json", json.encode(package, true) .. "\n")

local config = toml.decode(read("tool.toml"))
config.release = { enabled = true }
write("tool.toml", toml.encode(config))
```

JSON `null` decodes to `json.null`. Use `json.array({})` to create an empty
array, since an empty Lua table alone cannot distinguish JSON `{}` from `[]`.
Arrays decoded from JSON already retain that marker. Codec errors stop the task
instead of returning partially parsed data.

### Standard library and environment variables

The full Lua 5.4 standard library is loaded — `string`, `table`, `math`, `os`,
`io`, `coroutine` and `utf8`, all except `debug`. The interpreter is statically
linked, so **`require` can load plain Lua files but not C extension modules**
(no `lfs`, no `socket`).

`os.getenv`, `osdk.env` and `env` see the same environment as task children.
The task's own `env` takes precedence over project values. Variables released
from an outer activation return to their original values or `nil` if originally
unset. Other variables come from the parent process.

(Injecting into the real process environment would also make them agree, but it
would leak one task's `env` into every later task, the freshness state and the
trust checks — and `set_var` is a data race under threads.)

### This is not a sandbox

The config file has already passed the trust gate, and `run` in the same file
can execute arbitrary shell, so confining Lua would protect nothing. What the
host API offers is **convenience with correct semantics**, not isolation.

### A C compiler is needed at build time

Lua is compiled from source and statically linked by `mlua`, so there is no
runtime dependency — but building osdk needs a C compiler. It sits behind the
`scripts` feature, which is on by default; in a build with it disabled, inline
Lua and `.lua` file tasks report an error telling you to use another script
format or enable the feature.

Size: about +335 KB on osdk, and **not a single byte** on `osdk-shim` — the shim
only dispatches already-installed tools and never evaluates a task, so the
engine is not in its dependency graph at all.

## Timeouts

```toml
[tasks.e2e]
run = "pytest tests/e2e"
timeout = "5m"
```

Write `30s`, `5m`, `1h`, or a plain number of seconds. A malformed value is
rejected **before anything runs** rather than silently meaning "no timeout" —
asking for a limit and not getting one is the worst outcome available.

### The whole process tree is killed

When the limit expires, osdk terminates **every process the task started**, not
just the one it launched directly. That distinction is the common case rather
than an edge case: with `cmd /c npm test`, killing `cmd.exe` ends the task
immediately while the `node` it started keeps running, holding the port and the
files.

The mechanisms differ by platform:

- **Windows** uses a job object. The child is placed in the job at spawn time,
  processes it creates inherit the job, and terminating the job terminates all
  of them. `KILL_ON_JOB_CLOSE` is also set, so an osdk that dies unexpectedly
  has the tree reclaimed by Windows instead of leaking it.
- **Unix** uses `setsid` to make the child a process-group leader, then signals
  the group with `kill(-pgid)`: `SIGTERM` first, with five seconds to clean up,
  then `SIGKILL` for whatever ignored it.

Both set the grouping up **before** the process starts — once a process has
forked there is no reliable way to find all of its descendants.

Timeouts compose with teardown: a task killed by its timeout did start, so its
`run_post` still runs.

## Teardown that runs even on failure

```toml
[tasks.e2e]
depends = ["start-db"]
run = "pytest tests/e2e"
run_post = "docker compose down"
```

`run_post` runs after `run`, **including when `run` failed** — which is the
entire reason it exists. A final line inside `run` cannot do this: a failing
task never reaches it, and the test database stays up.

It belongs to the `run` family rather than the `depends` family, so it takes
**commands**. The common one-line cleanup needs no separate task that nobody
would ever invoke directly; when the teardown really is shared,
`{ tasks = [...] }` still works:

```toml
run_post = [{ tasks = ["stop-db", "notify"] }]
```

> mise calls this `depends_post`. That name reads as a kind of dependency and it
> is not one: prerequisites run before and decide whether the task runs at all,
> while teardown runs after and decides nothing.

### When it does not run

| Situation | Teardown | Why |
| --- | --- | --- |
| `run` succeeded | runs | — |
| `run` failed | **runs** | it started, so it has something to clean up |
| a dependency failed, `run` never started | skipped | nothing was set up |
| skipped as up to date by freshness | skipped | same |

### Exit codes

The **first** failure wins: if `run` exits 3 and teardown succeeds, the task is
still 3 — cleaning up is not passing. If `run` succeeds and teardown fails, the
task fails, because the machine is not in the state the task promised.

When teardown has several steps, **the rest still run after one fails** —
stopping halfway would strand exactly the resources this is meant to release.

> `run_post_windows` is not supported yet. For a platform-specific teardown, use
> `run_post = [{ tasks = ["cleanup"] }]` pointing at a task that has its own
> `run_windows`.

## Passing arguments

The simple case needs no declaration at all: a task with **exactly one command**
takes leftover arguments on the end.

```toml
[tasks]
test = "cargo test"
```

```
$ osdk run test -- --nocapture
# runs: cargo test --nocapture
```

Each appended argument is quoted for the task's shell, as npm does, so
`osdk run test -- "my file.txt"` arrives as one argument: single quotes for `sh`
and `pwsh`, double quotes for `cmd` (which still expands `%VAR%` inside them and
cannot carry an inner `"`; use an `argv` step for arbitrary values).

The rule keys on "one command step", not on "`run` was written as a string", so
`run = "cargo test"` and `run = ["cargo test"]` behave identically. Rewriting one
into the other never silently stops arguments from being accepted.

With more than one step the task **refuses**, and says how to fix it:

```
$ osdk run ci -- --nocapture
error: task `ci` does not accept arguments: it has several steps, so there is no
single place to append them. Add `{{args}}` to an argv step, or declare them
with [[tasks.ci.args]]
```

There is no guess at "append to the last one", because with several steps that
answer does not hold up: the last command? every command? what about tasks inside
a `{ tasks = [...] }` step? npm can append because a script is always exactly one
command.

### Declaring arguments

```toml
[tasks.deploy]
run = [{ argv = ["kubectl", "apply", "-f", "{{manifest}}", "--context", "{{env}}"] }]

[[tasks.deploy.args]]
name = "env"
help = "Target environment"
choices = ["staging", "prod"]

[[tasks.deploy.args]]
name = "manifest"
default = "k8s/app.yaml"     # having a default makes it optional

[tasks.deploy.options.replicas]
default = "3"

[tasks.deploy.flags.wait]
help = "Wait for rollout to finish"
```

```
osdk run deploy -- prod --replicas 5 --wait
```

Positionals use `[[...]]` arrays because **order is their meaning**; options and
flags are unordered, so they are tables. <code v-pre>{{args}}</code> stands for everything not
otherwise consumed and expands to **separate arguments**, never one joined
string.

Validation runs before any command does: a value outside `choices`, or a missing
required argument, is reported up front rather than halfway through.

### Why substitution only happens inside `argv`

<code v-pre>{{...}}</code> is substituted in `{ argv = [...] }` steps and **not** in `run`
strings. The reason is escaping:

| shell | can any value be escaped safely? |
| --- | --- |
| `sh -c` | yes (single quotes plus `'\''`) |
| `pwsh` | yes (single quotes plus `''`) |
| **`cmd /c`** | **no** — `%VAR%` expands before quoting is considered |

A feature that is safe on two platforms and injectable on the third is worse
than no feature, because it gets trusted. In an `argv` step each element becomes
one argument with no parser in between, so this is not "we escape carefully" but
"there is no parsing step left to inject into":

```
$ osdk run deploy -- prod 'x & echo pwned > bad.txt'
# manifest receives the whole string; & is never interpreted, bad.txt is never created
```

Pipes, redirection and globbing still belong in `run = "..."`, which simply does
not substitute. To pass arguments, use `argv` or a script file.

Arguments are also exported as environment variables such as `osdk_arg_env` and
`osdk_args` for the task named on the command line. Values enter the child's
environment block verbatim. Prerequisites and members of `{ tasks = [...] }`
groups receive their own task environment.
When reading the values in a `run` string, follow the shell's quoting rules.

## Incremental: skip when inputs have not changed

```toml
[tasks.build]
run = "cargo build --release"
sources = ["Cargo.toml", "crates/**/*.rs"]
outputs = ["target/release/osdk.exe"]
```

In the default mode, a previously successful task is skipped when its definition
and arguments are unchanged and every source is older than every matching output:

```
$ osdk run build
build: up to date, skipped
```

The default comparison is modification time. Three choices:

| `freshness` | Behaviour | When |
| --- | --- | --- |
| `"mtime"` (default) | Compare modification times | Cheap, but `git checkout` and CI cache restores rewrite timestamps |
| `"hash"` | Compare input content hashes and check that every positive output pattern matches a non-excluded file | Ignores timestamp-only changes, at the cost of reading every input |
| `"always"` | Never skip | Opt out of incrementality |

Both `mtime` and `hash` compare the task definition with its last successful run.
Editing `run` triggers a rerun even when the source files are unchanged. If the
cache lacks the record required by the current mode, such as after clearing the
cache or upgrading from an older version, the task runs once.

Both modes compare the parsed argument values. Using a default and explicitly
passing the same value are equivalent. Changing a value, the order of remaining
arguments, or their boundaries triggers a rerun. This applies to the task named
on the command line. `--dry-run` uses the same argument check.

Even when the hash matches, the task reruns if any positive `outputs` pattern
has no matching file. Files excluded by a `!` pattern do not count.
A symlink counts if it points to an existing regular file. A dangling symlink
counts as missing. The output scan skips symlinked directories.

In `mtime` mode, omitting `outputs` makes osdk compare source modification times
against the last successful run. The record lives in the cache directory.

### Two things worth knowing

**A pattern that matches nothing is an error, not "no inputs".**

```
$ osdk run build
error: task `build`: sources: ["src/**/*.typo"] matched no files; a pattern that
matches nothing would make this task's freshness check silently meaningless
```

A `sources` entry matching zero files makes the freshness check vacuous — the
task is then either skipped forever or rerun forever, while the config looks
perfectly fine. Failing outright is the only version of this that is debuggable.

**Globs are scanned from their literal prefix.** `crates/**/*.rs` descends into
`crates/` only, never the whole project. This is not a micro-optimization: a
measured scan rooted at the current directory next to a `target/` tree took
2,827.91 ms against 61.26 ms from the correct starting point — 46x. Prefer
patterns with a directory prefix; a bare `**/*.rs` walks everything.

Use `/` as the path separator in shared configurations. Use `[[]` and `[]]`
to match literal `[` and `]` in filenames. For example,
`sources = ['src/**/[[]slug[]].tsx']` tracks files named `[slug].tsx` under
`src/` on both Unix and Windows. At the project root, use `[[]slug[]].tsx`.
On Unix, backslashes escape characters, so `src/**/\[slug\].tsx` also works.
On Windows, backslashes separate path segments.

Prefix a pattern with `!` to exclude. Both positive and exclusion patterns
allow optional standalone `.` path segments and treat consecutive path separators
as a single separator.
For example, `outputs = ['dist/./libs/*.so', '!dist/libs/*.tmp.so']` excludes
temporary libraries in `dist/libs/`.
On Windows, `!dist\.\libs\*.tmp.so` excludes the same files.
On Unix, an entire `\.` path segment is equivalent to `.`, so
`!dist/\./libs/*.tmp.so` excludes the same files.

```toml
sources = ["src/**/*.rs", "!src/generated/**"]
```

### wait_for: ordering without scheduling

```toml
[tasks.serve]
run = "npm start"
wait_for = ["migrate"]
```

`wait_for` differs from `depends` in exactly one way: **what happens when the
named task is not scheduled**. `depends` pulls it in and runs it; `wait_for`
does nothing.

It says "if we are both running, I go second" without making the other task a
prerequisite — useful when two tasks touch the same resource but neither needs
the other's output.

Naming a task that does not exist is therefore **not an error**; it is the case
the field exists for. The cost is that a typo is silent, so `osdk task info`
prints the field for when the ordering does not come out as intended.
An alias in `wait_for` refers to the same task as `osdk run <alias>`, even
inside a group. Changing the alias target invalidates the waiting task's
freshness record. If the new target is not scheduled, the previous target
does not take its place.

A task always runs after its `depends` prerequisites. For example, if `build`
depends on `generate` and `generate` waits for `format`, scheduling both
`build` and `format` gives `format` → `generate` → `build`. If ordering hints
create a cycle, osdk ignores only the `wait_for` hints on that cycle. All
`depends` prerequisites still apply.

## Windows variants

```toml
[tasks.build]
run = "make"
run_windows = "nmake"
```

`run_windows` **replaces** `run` on Windows rather than adding to it.

The default interpreter is `cmd /c` on Windows and `sh -c` elsewhere. `sh` is
deliberately not the Windows default: requiring it would mean requiring Git for
Windows or Cygwin, which contradicts osdk's "install it and it works" premise.
Note that a developer machine may well *happen* to have `sh` on PATH — it can
even be one of osdk's own shims — so a config that relies on it works locally
and fails on a clean machine.

cmd receives the step text exactly as written (as `cmd /s /c "<step>"`,
the quoting Node uses for `shell: true`), so quotes in `run = 'echo "a b"'` are
cmd's to interpret and are not backslash-escaped on the way in.

To choose a different interpreter:

```toml
[tasks.deploy]
run = "./deploy.ps1"
shell = "pwsh -Command"
```

Or set a default for the whole config scope:

```toml
[task]
shell = "pwsh -Command"
```

## The environment a task sees

Before starting a task, osdk **injects the project's environment itself** — the
same one `osdk hook-env` gives a shell: tool bin directories prepended to
`PATH`, variables like `JAVA_HOME` and `GOROOT` exported per project config,
plus package-cache and model-provider variables.

When you leave a Java project for one that doesn't select Java, even
`cd ../B && osdk run test` restores the `JAVA_HOME` you had before activation.
If it was unset, it stays unset in the task. The task's `env` can override it.

This also applies to nested tasks without shell activation. If a task in project A
calls a task in B and only A selects Java, B sees the `JAVA_HOME` in effect before
A ran, including an empty or unset value. If A sets `JAVA_HOME` explicitly in its
task `env`, B inherits that value. Lua's `exec` can override it for one call.

So a task sees the tool versions the project declared **whatever directory or
shell it was invoked from**, and without the user having run `osdk activate`.
Tools already installed are selected without a network request. Missing tools
are installed only when the task explicitly lists their `[tools]` keys; osdk
does not parse commands or scripts to guess dependencies. A listed tool that is
still missing after that fails the task; any other declared tool that is not
installed is named once on stderr and left out, as in an activated shell, and
does not stop the task.

osdk also sets three variables:

| Variable | Meaning |
| --- | --- |
| `OSDK_TASK` | always `1`; marks the process as an osdk task |
| `OSDK_TASK_NAME` | the current task's name |
| `OSDK_TASK_ROOT` | the root of the task's project; the hook stands down only inside it |

The first exists so an osdk activation hook in a shell profile can tell that the
environment is already prepared and skip layering a second activation on top.

A task's own `env` overrides project variables. If it sets `PATH`, shell, argv
and Lua steps use that path as supplied, without any tool directories prepended.
On Windows, `Path` and `PATH` are equivalent.

```toml
[tasks.test]
run = "cargo test"
env = { RUST_BACKTRACE = "1" }
```

## Other fields

```toml
[tasks.release]
description = "Package release artifacts"   # shown by osdk task list
alias = ["rel"]                             # osdk run rel
tools = ["cargo:cargo-release"]             # installed on demand from [tools]
dir = "packaging"                           # relative to the config file
hide = true                                 # hidden from the listing
quiet = true                                # silence osdk's own output
when = { os = "linux" }                     # same filter syntax as [tools]
```

A task excluded by `when` is not treated as nonexistent:

```
$ osdk run linuxonly
error: task `linuxonly` is not available on this platform (os=linux)
```

`osdk task list` lists it separately too, rather than letting it vanish.

## Commands

| Command | Purpose |
| --- | --- |
| `osdk run <name>` | Run a task |
| `osdk run <name> --dry-run` | Print what would run |
| `osdk task list` | List tasks (`--hidden` includes hidden ones) |
| `osdk task info <name>` | Show the merged definition |
| `osdk task deps <name>` | Print the execution order, `wait_for` included |
| `osdk task add <name> --run <cmd>` | Add or update a task in the project config |
| `osdk task rm <name>` | Remove it from the project config |
| `osdk task edit <name>` | Open the config in `$EDITOR`, which may carry arguments, as in `code --wait` |

`add` edits the nearest project TOML and replaces the entire `run` field.
Repeat `--run` to supply the new steps in order. To change Windows-specific
commands, edit `run_windows` in TOML. `-d/--desc` replaces the
description when supplied, and the repeated `--depends` values replace the
entire prerequisite list. If the task is already defined in the TOML being
edited, omitted options and other fields, including `alias` and `run_post`,
retain their values. Use the task's original name for updates. If a new name
conflicts with an active alias, including an inherited alias, `add` reports the
conflict and leaves the file unchanged. Edit `alias` in TOML. To update an
inherited task at its source, edit the TOML that declares it.

When the project uses an external binding (`osdk project add`), the TOML being
edited is the one inside the binding directory: `add` and `rm` rewrite the
binding file instead of creating a local `osdk.toml` in the project tree that
would shadow it, so the binding's other tasks, tools and lock keep working.

Both `add` and `rm` support `[tasks]` and inline tables such as
`tasks = { build = "cargo build" }`.
A new task with one command and no metadata is written as a shorthand string.
Existing task tables keep their form. Updating a shorthand task expands it into
a table. `add` and `rm` preserve the surrounding comments, indentation and
ordering. Both commands validate the merged configuration before saving.
For example, removing an override can restore an inherited alias that conflicts
with a local task. To switch a `file` or `lua` task to `run`, edit the TOML
where that body is defined.

Note there is only `osdk run <name>`, never a bare `osdk <name>`: the bare form
gets shadowed by any subcommand added later, a trap mise hit and now advises
scripts against.

When a task fails, `osdk run` exits with that task's exit code, so it composes
directly into CI scripts.

## Trust

**Declaring a task does not require trust.** osdk never runs a task on its own:
there is no postinstall, no lifecycle hook, no automatic invocation — `[tasks]`
is read by `osdk run` and `osdk task` and nowhere else. Typing `osdk run build`
*is* the authorization, so demanding a trust record first asks the same question
twice, and a gate that fires on something you just asked for only teaches people
to approve without reading.

The contrast with `sys.pkg` makes the rule clear: it acts during `osdk pkg apply`,
which you did not request per package, so review has to happen beforehand. A
task only ever runs because someone named it. A `tools` list is likewise only a
declaration. If a required tool is missing, `osdk run` applies the normal install
trust scope immediately before acquiring it, so source overrides and
`allow_builds` are never acted on without review. Execution through a managed
shim retains the shim's existing trust checks as well.

**`[task]` does still require trust**, because it is not a command you name
but an ambient setting:

```
$ osdk task list          # only prints what is declared; needs no trust
build
test

$ osdk run test           # actually uses that interpreter, so it is refused
error: project config is not trusted: /path/to/osdk.toml
these keys need review because they affect what runs on this machine:
  task -- decides which interpreter runs your tasks, so a task may not run what it says
```

Note which command is refused: `osdk run`, not `osdk task list`. Listing only
reports what the file says and executes nothing, so it keeps working on an
untrusted project -- otherwise the route to *reading a config before deciding
whether to trust it* would itself be blocked.

Its `shell` field decides which interpreter **every** task in scope runs under.
A config that quietly sets `shell = "evil --run"` turns every later `osdk run`
into something other than what the task text says, with nothing at the call site
to reveal it. Review it, then `osdk trust`.

## Monorepos: tasks in sub-projects

A sub-project task runs in its declaring directory by default. Its relative
`dir` (including an inherited `[task].dir`) is resolved from that directory;
an absolute `dir` is used unchanged. This also applies when invoked from the
monorepo root with `//path:task`.

`task.roots` declares which directories are sub-projects. Their tasks join
the same table under `//<path>:<name>`:

```toml
# osdk.toml at the repository root
[task]
roots = ["apps/*", "packages/*"]

[tasks.hello]
run = "echo root"
```

```toml
# apps/api/osdk.toml
[tasks.build]
run = "cargo build"
```

```
$ osdk task list
//apps/api:build
//packages/ui:build
hello

$ osdk run //apps/api:build
```

The prefix is not decoration: without it, `packages/ui`'s `build` would replace the
identically named task in `apps/api`. This is the same addressing `[deps].roots` uses
for `//apps/api:uv` -- one syntax, not a second one.

**Only declared directories are read.** A directory with a perfectly good `osdk.toml`
sitting beside the others is not found unless a pattern covers it. For tasks this
matters more than it does for dependencies: a `run` line is an arbitrary command, so
"discovering a project by accident" means "discovering code to execute by accident".
Patterns match exactly as `[deps].roots` does -- segment by segment, single-level `*`
only, `..` rejected -- because both share one implementation rather than each having
its own.

### Dependencies across sub-projects

A `//` prefix in `depends` crosses sub-projects; without one, the name stays inside
the sub-project that declared it:

```toml
# apps/web/osdk.toml
[tasks.prep]
run = "npm run codegen"

[tasks.build]
run = "npm run build"
depends = ["//packages/ui:build", "prep"]
```

`//packages/ui:build` names the other sub-project; `prep` means the one **next to
it**, even though `packages/ui` has a task by that name too. A sub-project's config
therefore reads as what it literally says, and a `depends = ["prep"]` written before
the move into a monorepo needs no change.

Cycles are caught, across sub-projects as well:

```
$ osdk run //apps/web:build
error: config error: task dependency cycle: //apps/web:build -> //packages/ui:build -> //apps/web:build
```

Both ends are named, so you can see which edge to remove.

### A sub-project cannot declare `[task]`

A sub-project contributes task **definitions** only. `[task]` holds
scope-wide settings, and `shell` among them decides which interpreter every task runs
under. That power stays with the config that declares `roots` -- the one you actually
reviewed and ran `osdk trust` on.

```
$ osdk task list
error: config error: apps/api/osdk.toml: a sub-project cannot declare `[task]`;
runner defaults such as `shell` belong to the config that declares `task.roots`
```

An **error**, not a silent omission: a setting that is written down, has no effect and
draws no complaint is worse than an error, because its author believes it worked.

### Declaring roots means `osdk run` needs trust

`roots` lives in `[task]`, and that table is already behind the trust gate
(previous section). So declaring sub-projects makes `osdk run` ask for `osdk trust`
first -- not a new gate added for monorepos, but the existing one inherited
automatically. `osdk task list` keeps working, because it reports without executing.

## What this is not

osdk tasks are a **task runner**, not a build system. Make's pattern rules
(`%.o: %.c`) and automatic variables (`$@` / `$<`) are deliberately not
provided: they are a language for generating one rule per file, and adopting
them means also owning dependency-chain inference, VPATH, and intermediate-file
lifetimes — that is make's full complexity. Neither mise, just, Task,
cargo-make, npm scripts, deno task, nor Turborepo offers pattern rules; the
judgement is unanimous.

Compiling a source tree is cargo's, tsc's, or go build's job. The task runner's
job is to **invoke them with the right tool versions and environment**.
