# `[tasks]`

声明 `osdk run <name>` 执行的项目任务。任务默认是 phony；配置通过 trust 后才会执行。

## 任务正文四档

```toml
[tasks]
fmt = "cargo fmt --all"                         # 1. 单行 shell

[tasks.ci]
run = [                                         # 2. 多步骤
  "cargo fmt --all --check",
  { argv = ["cargo", "test", "--workspace"] },
  { cmd = "optional-check", ignore_error = true },
  { tasks = ["lint", "test"] },                # 并行子任务并等待
]

[tasks.release]
file = "scripts/release.ps1"                    # 3. 脚本文件

[tasks.generate-file]
file = "scripts/generate.lua"                   # 4. 文件 Lua（内嵌解释器）

[tasks.generate]
lua = """                                       # 4. 内嵌 Lua
mkdir(join(root, "dist"))
write(join(root, "dist", "version.txt"), "1.0\n")
"""
```

`run`、`file`、`lua` 互斥；`run_windows` 只替换 `run`。完整字段：

| 字段 | 语义 |
| --- | --- |
| `run` | 字符串或步骤数组；串行、失败即停 |
| `run_windows` | Windows 专属的 `run` 替换 |
| `file` | 脚本路径，相对声明它的配置文件；`.lua` 使用内嵌 Lua 运行时 |
| `lua` | 内嵌 Lua 5.4 |
| `run_post` | 正文开始执行后总会跑的收尾步骤，包括正文失败 |
| `description` | `task list` 展示文本 |
| `alias` | 任务别名数组 |
| `depends` | 前置任务，会加入执行图 |
| `tools` | 依赖的 `[tools]` 键；运行前自动安装缺失项，包括 lazy 工具 |
| `wait_for` | 只排序已在执行图里的任务，不主动加入。成环时只忽略环上的 `wait_for`，保留 `depends` |
| `env` | 子进程与 Lua host API 的任务环境 |
| `dir` | 工作目录，相对声明配置 |
| `shell` | shell 覆盖，如 `pwsh -Command` |
| `hide` / `quiet` | 隐藏列表项 / 抑制 osdk 进度 |
| `when` | 平台过滤 |
| `timeout` | `30s` / `5m` / `1h` / 秒数；超时终止整棵子进程树 |
| `sources` / `outputs` | 新鲜度输入/输出 glob |
| `freshness` | `mtime`（默认）/ `hash` / `always` |
| `args` / `options` / `flags` | 声明位置参数、命名选项和布尔 flag |

跨平台的 glob 用 `/` 分隔路径段，用 `[[]` 和 `[]]` 匹配文件名里的字面字符 `[` 和 `]`。
`sources = ['src/**/[[]slug[]].tsx']` 在 Unix 和 Windows 上都能跟踪 `src/` 下名为
`[slug].tsx` 的源文件，根目录中的同名文件写作 `[[]slug[]].tsx`。
Unix 上的反斜杠用于转义字符，也可以写 `src/**/\[slug\].tsx`。Windows 上的反斜杠用于分隔路径段。
正向模式和排除模式都可以省略独立的 `.` 路径段，连续的路径分隔符等同于一个。
`outputs = ['dist/./libs/*.so', '!dist/libs/*.tmp.so']` 会排除 `dist/libs/` 中的临时库。
在 Windows 上，`!dist\.\libs\*.tmp.so` 会排除同一批文件。
在 Unix 上，完整的 `\.` 路径段也等同于 `.`，如 `!dist/\./libs/*.tmp.so`。

`mtime` 和 `hash` 都比较上次成功运行时的任务定义，改 `run` 或缺少缓存记录会重跑。
`mtime` 比较源文件与匹配产物的修改时间，省略 `outputs` 时改用上次成功运行的时间。
哈希命中时，每个正向 `outputs` 模式都必须匹配至少一个未被 `!` 模式排除的文件。
指向现有普通文件的符号链接也算匹配。断链视为产物缺失，扫描只遍历实际目录。
`wait_for` 使用和 `osdk run` 相同的生效别名。别名指向变化时，等待它的任务会重跑。
新目标未被调度时，旧目标不会代替它参与排序。
两种模式都比较解析后的实参，包括默认值和保留顺序、边界的剩余参数。实参只影响命令行点名的任务。

`argv` 步骤里的 `{{name}}` 与 `{{args}}` 按 argv 边界展开；不要把不可信参数插进 shell
字符串。Lua 完整 API、短名、exec capture、fs/path/JSON/TOML 见
`reference/run/lua.md`。

`tools` 只接受已在当前 `[tools]` 中声明的键，不接受临时 `tool@version`。当前平台 lock
有对应项时优先使用其精确重放请求，否则解析配置版本和 option。`osdk run`
会在任务图开始前校验全部引用并只安装缺失项；`depends`、并行 task 步骤与 `run_post`
引用到的任务都会参与。该显式依赖会安装 `lazy = true` 的工具。`--no-deps` 只跳过
`[deps]`，不跳过这里的工具依赖；命令文本不会被自动解析来猜工具。

## 参数声明

```toml
[tasks.deploy]
run = [{ argv = ["deploy", "--env", "{{environment}}", "{{args}}"] }]

[[tasks.deploy.args]]
name = "environment"
help = "Target environment"
choices = ["staging", "production"]
default = "staging"               # 有 default 才是可选位置参数

[tasks.deploy.options.replicas]
help = "Replica count"
choices = ["1", "2", "3"]
default = "1"

[tasks.deploy.flags.wait]
help = "Wait for rollout"
```

单条命令的任务会把剩余参数追加到命令末尾，每个参数按该任务的 shell 加引号（`sh`/`pwsh`
单引号，`cmd` 双引号；`cmd` 下 `%VAR%` 仍会展开），因此含空格的参数保持为一个参数。
位置参数按数组顺序解析；可选位置参数后不能再出现必填位置参数。未知 `--flag` 会进入
剩余参数，`--` 会停止 option 解析。shell 字符串不做 `{{name}}` 插值；值仅在 `argv`
步骤中安全替换，或作为 `osdk_arg_<name>` / `osdk_args` 环境变量传入。

## 文件任务

默认扫描配置根下的 `osdk-tasks/` 与 `.osdk-tasks/`：

```text
osdk-tasks/build.ps1         -> build
osdk-tasks/test/units.ps1    -> test:units
osdk-tasks/test/_default.ps1 -> test
```

文件名去扩展名成为任务名，目录用 `:` 分隔，`_default` 代表目录本身。`.lua` 在所有平台
都由 osdk 内嵌解释器执行，不需要系统 Lua、shebang 或执行位；Windows 选择同词干的
`.ps1` / `.bat` / `.cmd` 等可执行变体；Unix 可用 shebang 文件。文件头支持：

```text
#OSDK description="Build artifacts"
#OSDK depends=fetch,lint
```

解析在第一行非注释内容处停止。用 `task.includes` 替换默认搜索目录；也可在
任务对象中用 `file = "scripts/release.ps1"` 显式指向脚本。
