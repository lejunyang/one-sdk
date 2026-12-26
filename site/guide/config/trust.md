# 项目配置信任

```text
osdk [--yes] trust [PATH]
osdk trust list
osdk untrust [PATH]
```

`PATH` 可为配置文件或目录；目录会从该处向上找最近项目配置。

## 哪些键需要信任

判据仍然按**键**，但门是**按命令的作用域**开的：一个命令只会被它实际能碰到、
能让其生效的键挡住。信任的本质是「未经审阅的配置不得做事」，所以从不做事的命令
那里什么也收不到。

四类作用域及其检查的键：

| 作用域 | 到达它的命令 | 检查的键 |
| --- | --- | --- |
| 安装 | `install`、`use`、`upgrade`、`lock`、`self upgrade`；以及所选 task 需要获取缺失 `tools` 时的 `run` | `settings` 的校验开关与 catalog、`sources`、`registries`、`tools.allow_builds` |
| 依赖 | bare `install`、`run`/`exec`（默认）、显式 `deps` | `sources`、`registries`、`[deps]` 内的 registries/build/自定义 `run` |
| 运行任务 | `run`（非 `--dry-run`） | `[task]`：其 `shell` 决定每个任务由谁解释 |
| 系统包 | `pkg apply` | `[sys.pkg]` 中**在本机适用**的条目 |
| 容器 | 任何 `container` 操作 | `[container]` 的 runtime/builder/registries |

受管键与各自的原因：

| 键 | 原因 |
| --- | --- |
| `[sources]`、`[registries]` | 改变子进程的下载目的地 |
| `settings` 的 `verify_signatures`、`require_checksums`、`attestations` | 关掉或降级对产物的校验 |
| `settings` 的 `python`、`java` | 二者的 `catalog_url` 决定安装哪份运行时字节 |
| `[tools]` 中显式打开的 `allow_builds` | 让 npm 生命周期脚本运行，或让 pypi 构建源码包（运行 `setup.py`/构建后端）的开关 |
| `[tools]` 中的 `cargo:` 条目（含别名指向的） | 编译 crate 必然运行其 `build.rs` 与过程宏，没有可关闭的开关；版本变化即新代码，需重新信任 |
| `[deps.<p>]` 的 registries/自定义 `run`/build 开关 | 重定向依赖来源或执行任意命令 |
| `[sys.pkg]`（仅 `pkg apply`） | 装到系统全局、可能提权，且不受 `osdk.lock` 覆盖 |

两个值得注意的收紧：

- **`[sys.pkg]` 只挡 `pkg apply`，且只在有适用条目时。** 一个所有包都声明为
  `when = { os = "linux" }` 的配置，在 Mac 上不挡任何命令；管理器在本机不存在的条目（如
  Windows 上的 `apt:` 条目）同样不挡——在这里永远不会执行的包不需要审阅。
  `pkg status`/`plan`/`doctor` 本来就只读，同样不要求信任。
- **`[models]` 在任何命令里都不要求信任，** 包括写了 `endpoint` 的条目。模型
  字节是内容，osdk 从不执行它们；下载仍按锁定摘要校验，换端点无法把内容拉取
  变成代码执行。

**声明安装哪些工具或包本身不需要信任**，`[tools]`、`[alias.tools]` 都不需要，其中的
`npm:`、`github:`、`http:`、`go:`、`pypi:`、`conda:` 条目也不需要：npm 安装默认
传 `--ignore-scripts`，`pypi:` 默认只装 wheel，`http:` 制品缺 `sha256` 直接拒绝，`go:` 以 `CGO_ENABLED=0` 构建。
唯一的例外是 `cargo:`：`cargo install` 只能从源码编译，而编译会执行依赖图里每个
`build.rs` 和过程宏，所以声明它本身就是授权，见上表。
这和在 `package.json` 里加一行依赖是同一件事——新增包、升降版本都不会要求重新信任。

`settings.node`（只有 `corepack` 一个 bool）和 `settings` 的 npm 选择（
`default_installer`，在 npm 与 pnpm 间二选一，且是最低优先级兜底）同样不需要信任。

`osdk config list` 会警告并忽略未知的顶层键和配置段。例如，看到 `[toolz]` 的
警告时，请检查是否想写 `[tools]`。需要检查信任的命令仍会要求批准这些未知键和
配置段。检查安装权限时，未登记的 `settings` 键也需要批准。

被拒绝时 osdk 会逐条列出需要审阅的键和原因。键名里如果有 `://`，警告和拒绝信息会
用 `<redacted>` 隐去它，以免泄露凭据。请在对应配置文件里查看原键名。

## 拦截范围：命令作用域决定一切

- **只读查看**：`list`、`current`、`where`、`doctor`、`completions`、`config get`/
  `config list`，以及 `task list` / `task info` / `task deps`。它们只汇报、展示状态，
  不安装、不下载、不执行任何东西，所以即使配置含受管键也不被拒绝。这也正是你
  **决定要不要信任之前**会用的命令——把它们挡住，等于把判断依据和出口一起藏起来。
- **信任管理本身**：`trust`、`untrust`，不读取项目配置。
- **`config set` / `config unset` / `config migrate`**：把一份未信任配置改回正常的手段，挡住它就
  等于用那份配置本身堵死了唯一出口。
- 其余命令按上表的作用域把关。一个命令可以带多个作用域：bare `install` 同时
  到达「安装」与「依赖」，`run`/`exec` 默认同时到达各自作用域与「依赖」；
  `--no-deps` 摘掉依赖作用域，`--dry-run` 让 run 一个作用域都不剩。

**经 shim 分派的工具是另一条线。** `cargo`、`node` 这类命令由 shim 启动，而
shim 只对它自己会走到的键把关（`sources`、`registries` 之类决定子进程从哪拉取
的）。像 `[sys.pkg]`、`[task]` 这种 shim 永远读不到的表，不会影响你在该目
录下正常使用工具。CLI 和 shim 共用同一份批准。例如，在已批准 npm registry 的项目中新增一段仅含 Linux 软件包的 `[sys.pkg]`，macOS 和 Windows 上的 Node shim 仍接受原有批准。

## 信任身份与失效

```bash
osdk --yes trust                 # 最近项目配置
osdk --yes trust ./osdk.toml     # 指定文件
osdk trust list                  # 列出记录及其状态
osdk untrust                     # 撤销最近项目配置
osdk trust prune --dry-run       # 预览将清理哪些死记录
osdk trust prune                 # 清理配置文件已不存在的记录
```

`trust list` 给出四种状态，它们的正确处置并不相同：

| 状态 | 含义 | 该做什么 |
| --- | --- | --- |
| `active` | 文件在，受管键与批准一致 | 无需处理 |
| `changed` | 文件在，受管键变了 | 审阅后重新 `osdk trust` |
| `missing` | 文件没了，父目录还在 | `osdk trust prune` 可清理 |
| `unreachable` | 父目录也读不到 | 先确认卷是否挂载，**不会**被 prune |

`prune` 只删 `missing`。这一点是刻意的：`changed` 意味着项目还在、只是需要重新过目，
把它删掉会变成日后一句无从解释的「未受信任」；而 `unreachable` 在 Windows 上正是 U 盘、
网络共享或 WSL 挂载点掉线的样子，当垃圾清理会在卷恰好没挂载时删掉有效批准。
`--dry-run` 与实际执行用同一份候选列表，所以预览就是即将发生的事。

持久信任身份由配置的规范路径，与**上表所列受管键**的规范化 TOML 内容的 BLAKE3 共同
决定。哈希只覆盖受管键，因此两道门用的是同一个判据：一处不需要信任的改动，也不会
让已有记录失效。改工具版本、新增依赖、调 `jobs`、加注释、改空白或调整键顺序都不会
使记录变为 `changed`；改动受管键会，移动仓库则使其变为 `missing` 或 `unreachable`。
软链接解析到真实目标。trust store 位于 `$OSDK_CONFIG_DIR/trusted-configs.toml`。

外置项目配置（见[外置项目配置](../project/external-config)）的信任对象仍是外置目录里
那份真实 `osdk.toml`：信任按它的真实路径、项目根与受管内容审批。外置项目根被移动
后用 `osdk project relocate` 更新绑定，物理配置路径随之变化，信任记录需要重新
`osdk trust` 审批，不会自动跟随。

CI 可设置 `OSDK_TRUSTED_CONFIG_PATHS`，值是操作系统路径分隔符连接的已审阅文件或
目录。匹配文件或位于匹配目录下的项目配置会在本次进程中视为 trusted，不写本地
trust store。`trust`/`untrust` 自身只加载用户配置，防止未信任项目影响自己的审批。

`osdk config set` 和 `osdk config unset` 同样在信任检查之前执行。否则出口会被它自己
要撤销的那份配置堵死——`unset` 将无法删掉正导致拒绝的那个键。这两个命令只针对指定
文件里的指定键，不会执行未受信任配置的任何内容。`config get` 和 `config list` 同样
不被拒绝：它们只展示那份配置的合并结果，不做任何事。
