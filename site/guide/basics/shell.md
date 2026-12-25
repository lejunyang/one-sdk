# Shell 激活与补全

shim 让任何进程都能按当前目录使用正确的版本，shell 激活则在提示符处切换整套环境。本页说明二者的工作方式、接入命令和补全脚本；决定哪些命令进入 PATH 见[控制哪些命令进 PATH](./path-control)。

## Shim 与 Shell 激活

安装和 `use` 会生成 shim；如果安装目录变化，可重建：

```text
osdk reshim
```

若多个 owner 提供同名命令，`reshim` 会保留无冲突命令的重建结果，移除冲突的受管 shim，
最后一次列出所有冲突及各来源路径（受管工具还包含版本），并返回非零退出码。
仅有 npm/pnpm 等原生全局目录之间的冲突也会报告。它不会任选一个来源或删除包。

对动态工具，`reshim` 只为配置精确匹配的 `.osdk-install.json` schema 1 身份发布 launcher，
不会选择同版本的其他根，旧 `.osdk-tool.json` 状态也永远不可执行。

shim 在每次执行时按当前目录解析版本，因此 IDE、CI 和未安装 prompt hook 的进程也
能使用项目 pin。同一工具的子进程也可重新经过 shim 选择所在项目的版本；递归检查
针对解析后的目标文件，拒绝指回 osdk 的二进制、链接或生成的包装脚本。Windows `.cmd`/`.bat` 目标通过
`%ComSpec% /D /S /C call` 执行以保留参数、stdin/stdout 和状态。生成的 `.cmd` 包装
按系统 OEM 代码页写入安装路径，让没有控制台、回退到 OEM 代码页的 cmd 也能进入非
ASCII 安装路径；遇到 OEM 代码页表达不了的字符时，再在引用行前用 `chcp 65001` 切到
UTF-8 兜底。

当前目录没有适用的版本声明时，归属明确的已有 shim 可使用
[原 PATH 上的合格工具](../config/tool-selection#unselected-shims)。

### 查询 shim 将执行什么

集成编辑器、沙箱或其他工具时，可直接查询 launcher，不运行目标命令：

```bash
osdk which python
osdk which python --json
osdk which my-cli --json
```

默认输出选中的可执行文件路径，`--json` 输出完整运行计划；`osdk where` 仍返回工具的安装根目录。

查询使用当前目录和现有安装，遵循相同的动态安装身份、全局包和版本选择；不安装、不自动更新、不执行版本探针。JSON 包含 `schema_version`、`selection`、`backend`、`version`、`executable`（保留 launcher 路径）、`real_executable`、`argv_prefix`、`bin_dirs`、`install_roots`、`runtime_env` 以及 `requires_verification`。运行时 PATH 碰撞由 `launcher_overrides` 和 `override_insert_at` 描述，不会为查询生成缓存入口。未找到命令时返回非零退出码。

`requires_verification` 表示正式执行可能还要核实外部工具版本或系统选择。输出不含继承的环境或注册源认证；目录只是执行所需安装路径，不是沙箱挂载授权。完整 shim 执行与查询的区别见[解析实现](../../internals/resolution)。

Shell 激活命令：

```text
osdk activate bash|zsh|fish|powershell|pwsh
osdk deactivate bash|zsh|fish|powershell|pwsh
```

常见接入方式：

```bash
eval "$(osdk activate bash)"
eval "$(osdk activate zsh)"
osdk activate fish | source
osdk activate powershell | Invoke-Expression
```

macOS 自带的 Bash 3.2 开启 `set -u` 时，即使 `PATH` 为空，也可以激活和停用环境。

hook 在 prompt/目录变化时重新计算环境。PATH 顺序为：

```text
已生成 shims > 独立 npm/pnpm/yarn > Node > 其他 backend > 原 PATH
```

它还导出 backend 环境、下游缓存和已启用的模型 adapter。osdk 保存所有被管理变量
的原值；`deactivate` 移除 hook 并恢复环境。PowerShell hook 带重入保护。

每次刷新只替换 osdk 自己加进 PATH 的条目，并放回原来的位置。激活之后你自己加的
目录会留在原处：在 shell 里激活的 Python venv 仍排在 osdk 的 Python 前面，IDE 给
终端加的条目也会保留。`deactivate` 只移除激活插入的条目。已有目录（包括持久配置的
shims）在刷新或停用后仍保持原有顺序和出现次数。
如果 Zsh 在激活前已启用 PATH 自动去重（如 `typeset -U PATH path`），激活会暂时前置
同名目录，切出项目或停用时放回原位。从该会话直接继承激活状态的子 shell 也能恢复这些位置。
如果你在原 Zsh 会话或继承激活状态的 Bash、Zsh、Fish、PowerShell 中删除了普通目录的最后一份，
刷新和停用后该目录仍保持删除。和 osdk 插入段同名的原有目录会恢复原位。

已知限制：Zsh 在激活后才启用去重，或从其他 shell、`osdk exec`、任务继承已插入工具目录的
PATH 后才去重，可能折叠原有目录，包括持久配置的 shims。osdk 只恢复在激活时记录的条目，
因此停用、切出项目或导出的 PATH 可能缺少这些目录。
如果经常使用去重，请在未继承激活状态的新 Zsh 会话里先设置唯一属性，再加载 osdk 激活。

### 没有 shell 钩子时

IDE、CI 步骤、容器、计划任务和 `pwsh -NoProfile` 都不会运行钩子。shim 在持久 PATH
上，所以命令本身仍按目录选对版本；缺的是钩子导出的变量——backend 环境
（`JAVA_HOME`、`ANDROID_HOME`……）、下游缓存目录和模型 adapter——以及没有 shim 的
命令。两个入口补上这部分，都与钩子共用同一份计算：

```bash
osdk env                           # dotenv，默认格式
osdk env --format json
osdk env --format bash             # 或 zsh、fish、powershell
osdk exec -- cargo build           # 不带 --tool，在这个环境里运行
```

- **dotenv / json** 写出完整的 PATH，因为读文件的一方没法表达「在原 PATH 前追加」。
  PATH 以当前 PATH 去掉激活加入的条目为基础，所以在已激活的 shell 里导出，也不会把
  别的目录的工具写进文件，之后加入的目录（例如 venv）则会保留。dotenv 的值不加引号：`docker --env-file` 会把引号当成值的一部分，而大多
  数 dotenv 解析器会去掉它。含换行的值写不进 dotenv，会报错并提示改用 json。
- **shell 格式**只做在原 PATH 前追加的 `export`，没有钩子的 `OSDK_ORIG_*` /
  `OSDK_MANAGED_ENV` 簿记，适合在未激活的 shell 或 CI 脚本里执行一次，
  例如 `eval "$(osdk env --format bash)"`。不要放进 rc 文件代替 `activate`：它不会
  随目录切换。
- **`osdk exec -- <命令>`** 不带 `--tool` 时什么都不安装；选中但未安装的工具与激活的
  shell 一样只在 stderr 提示并被跳过，其余工具照常可用。命令确实需要它时先
  `osdk install`，或用 `--tool` 声明。从已激活的 shell 调用时，外层激活设置
  而当前目录不设置的变量，会恢复成激活前的值。带 `--tool` 时行为不变。

导出的是**当前目录**的环境，项目选择随目录不同而不同；IDE 打开别的项目时需要重新
导出。

### 挑选要生成的 shim

默认给每个可执行文件都生成 shim。`[settings.shims]` 可以收窄范围：

```toml
[settings.shims]
include = []                      # 非空时只生成匹配项——对**所有**工具生效
exclude = ["android-ndk:*"]       # 最后生效，因此总是胜出
expose = []                       # 增量放行默认被挡下的命令，不影响其他工具

[settings.shims.tools."conda:m2-base"]
expose = ["make", "sh"]           # 按工具覆盖，未写的字段继承全局
```

`include` 是**全体工具**的白名单，`expose` 只做加法。要取回某个被挡下的命令用
`expose`；要收窄某个工具，优先用 `[settings.shims.tools."<id>"]` 下的 `include`，它
的作用域限定在该工具内。完整语义与模式语法见
[控制哪些命令进 PATH](./path-control)。

模式支持 `*` 与 `?`，忽略大小写；带 `backend:name` 前缀时只作用于该 backend。
排除只是不生成 shim——工具仍然装着，激活后仍在 PATH 上，`osdk exec` 也可用。例外是
conda 这类与依赖闭包共用 prefix 的安装：激活不把它的目录放上 PATH，只经 shim 触达，
详见[依赖闭包里的命令](./path-control)。
改完执行 `osdk reshim` 生效。

生成与路由读的是同一份判定，因此被排除的 backend 也不会在运行时抢到某个
共享的命令名。

## 补全

```text
osdk completions bash|elvish|fish|powershell|pwsh|zsh
```

命令把补全脚本写到 stdout；请按 shell 的惯例保存或 source。例如：

```bash
osdk completions bash > ~/.local/share/bash-completion/completions/osdk
osdk completions zsh > ~/.zfunc/_osdk
osdk completions fish > ~/.config/fish/completions/osdk.fish
```
