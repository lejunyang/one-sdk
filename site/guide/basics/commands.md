# 安装、切换与查询

本页是日常最常用的命令：安装与锁定、设置当前版本、查看本地与远程版本、临时执行，以及版本别名和工具名别名。工具专用选项见各[语言与运行时](../runtimes/overview)页面，lock 的精确读写规则见[可复现锁文件](../project/lockfiles)。

## 安装、锁定、检查和升级

```text
osdk install|i [TOOL[@VERSION] ...] [-o|--opt KEY=VALUE ...] [--include-lazy]
osdk lock [TOOL[@VERSION] ...] [-o|--opt KEY=VALUE ...]
osdk outdated [TOOL[@VERSION] ...]
osdk upgrade [TOOL[@VERSION] ...] [-o|--opt KEY=VALUE ...]
osdk upgrade -g|--global [TOOL ...]
```

| 命令 | 行为 |
| --- | --- |
| `install` | 安装一个或多个工具并生成 shim；裸项目安装优先消费当前平台 lock，缺失时从配置解析并写回精确 lock；除非带 `--include-lazy`，否则跳过 lazy 条目 |
| `lock` | 解析请求并写入按平台分区的 `osdk.lock`，不安装；Rust 浮动 channel 仍保存为 channel 名 |
| `outdated` | 重新解析配置或显式请求，报告目标精确版本尚未安装的工具；不读取 lock |
| `upgrade` | 重新解析、安装，并刷新 lock；不以旧 lock 为输入 |

`-o/--opt` 可重复且必须为 `KEY=VALUE`。同一键后值覆盖前值；在多工具调用中，
同一组选项会应用到每个工具，因此不要把只属于一个 backend 的选项混用于不同工具。

```bash
osdk --jobs 4 install node@20 go@1.22 python@3.12
osdk install --include-lazy
osdk install rust@stable -o profile=minimal -o components=clippy,rustfmt
osdk lock node@20 -o arch=arm64
osdk outdated node@20 python@3.12
osdk upgrade
```

显式 `install TOOL...` 只做一次性共享安装，不修改项目 `[tools]` 或 lock。要把工具加入项目，
使用 `osdk use TOOL@VERSION`；它会安装工具，并原子更新项目配置与当前平台 lock。

结构化 `[tools]` 条目可设置 `lazy = true`，使裸安装默认跳过它；
`--include-lazy` 会把所有这类条目纳入安装。显式点名工具已经表达安装意图，因此不需要该
开关。被纳入工具所需的 runtime 依赖即使自身标为 lazy，也仍会安装。lazy 工具在安装前，
shell 激活、`osdk env` 与不带 `--tool` 的 `osdk exec` 会跳过它而不是报错，因为未安装正是
它的常态。

更精确的读写矩阵、跨平台区段和陈旧 lock 行为见[可复现锁文件](../project/lockfiles)。
Rust 的 `stable`、`beta`、`nightly` 等浮动 channel 不会被锁成具体发行版本；需要
不可变重建时应使用明确版本或带日期的 toolchain。

## 升级全局工具

```bash
osdk upgrade -g github:lejunyang/ai-auto-desktop
osdk upgrade -g aad  # 已安装全局工具提供、归属唯一的命令
osdk upgrade --global
```

`-g/--global` 只读取用户配置中的工具选择、下载源与设置，忽略当前项目配置、版本文件
和 lock；当前项目即使未受信任或内容无效也不会影响它。省略工具名时升级全部适用的
全局选择（包括 lazy 条目），指定工具名或已配置别名时只升级这些工具及其受管 runtime。
不兼容当前平台的 `when` 条目不会被纳入。结果写入用户 `config.toml` 旁的 `osdk.lock`，
保留未升级工具的 lock 条目以及其他平台区段，不改项目文件。

工具名和已配置别名优先匹配；否则可传已安装全局选择导出的命令，如 `aad`。只在当前
全局选择实际发布的命令中查找，遵守 shim 的包含/排除设置；不按包名后缀猜测，也不读取
或执行 PATH 上的外部程序。多个选择提供同名命令时报错并列出候选，须传完整工具 ID 或
配置别名。过期版本、不再选择的安装、依赖包默认不拥有的命令不参与匹配。

升级保留原全局约束、backend 选项、`when` 和 `lazy`：`20` 只升级 20.x，精确版本仍是
原版本。全局模式的工具名、别名和命令名都不接受 `@VERSION` 或 `-o`；要修改约束或选项，使用
`osdk use -g TOOL@VERSION -o KEY=VALUE`。未全局选择的工具先用 `use -g` 添加。
`npm:` 包继续使用受控全局 npm/pnpm prefix 与原生 lock，不会变成项目隔离安装。

## 设置当前版本与卸载

```text
osdk use|u TOOL[@VERSION] [-g|--global] [-o|--opt KEY=VALUE ...]
osdk uninstall|rm TOOL@VERSION
```

`use` 先安装并生成 shim，再写 pin：默认修改最近的项目配置；若不存在，则在当前
目录创建 `osdk.toml`。`--global` 改写用户 `config.toml`。显式输入的版本前缀或通道
会原样保存；裸工具名则保存刚解析出的精确版本。

显式 `use TOOL@latest`（包括 `-g`）会先解析当前版本来源中的最新匹配版本；有新版本则
安装并切换，目标版本已安装则提示已是最新并复用，不会强制重装。其他显式前缀或范围
同样先解析；裸 `use TOOL` 可以复用本地匹配版本。`upgrade` 总是重新解析请求约束，
而 `install --force` 用于重装。离线时只能解析已有缓存或本地 catalog，不能确认远端最新。

`uninstall` 通常要求精确版本，且该版本必须已安装（`17.0.10` 也指代 `17.0.10+7` 这个安装；
否则报错，而不是报告成功）；前缀优先选择名称恰好相同的已安装版本，否则选择前几段
完全匹配的最新已安装版本（`go@1.2` 不会匹配 1.22.x），其他非精确请求会拒绝。
显式 Rust 名称如 `rust@v1.98.0` 会优先查询和卸载同名登记项，`latest` 也遵循这个优先级。
若不存在名为 `latest` 的登记，`where rust@latest` 会像裸 `rust` 一样查看当前选择，
而 `uninstall rust@latest` 与裸 `uninstall rust` 会按 `stable` 在已安装登记中定位：
等价工具链名（例如只登记了 `stable-gnu`）也会命中并连同 marker 一起卸载，没有匹配时
报错而不是报告成功。`where rust@stable` 与 `uninstall rust@stable` 用同一条匹配规则，
选中同一个登记。多个普通登记（如 `stable`、`stable-gnu` 与完整 host 名）可能指向同一个
rustup 工具链根：卸载其中一个会删除该物理根，并清理解析到同一根的全部普通登记；链接登记
保持独立身份，不会被连带删除。脚本若要在删除前核对目标，应在 `where` 与 `uninstall` 中都使用实际
工具链名，不要用 `rust@latest` 代替。
该命令需要交互确认，
自动化中应传 `--yes`。普通卸载 `npm:` 工具只删除[隔离副本](../tools/npm)，保留全局选择。
卸载其他动态工具时，osdk 会一并移除仍选中该版本的用户全局 pin 和用户锁条目。
项目配置和项目锁不变。卸载完成后
会回收刚变为无引用的 CAS 对象。Shell 激活遇到已配置但未安装的工具时，不会静默使用系统 PATH 上的同名命令：
prompt hook 照常激活其余已安装的工具，并在提示符上方打印一次
`osdk：<目录>：未安装 node@20；其余工具已激活。运行 `osdk install` 安装`（同一目录、
同一组缺失工具只提示一次）。`osdk env`、不带 `--tool` 的 `osdk exec` 和任务看到的是同一份
环境：缺失的工具在 stderr 提示一次后跳过，其余照常可用，因此一个声明了但这次用不到的工具
（例如 CI 上不构建 Android 时的 Android SDK）不会让命令一行没跑就失败。需要某个工具时
显式声明它：`osdk exec --tool`，或任务的 `tools` 列表——任务声明的工具会按需安装，
仍缺失则任务报错。

## 查看本地与远程版本

```text
osdk list|ls [TOOL]
osdk list-remote|lsr TOOL [FILTER]
osdk current [TOOL]
osdk current TOOL --sources [--project DIR] [--json] [--probe]
osdk where TOOL[@VERSION]
osdk reshim
```

| 命令 | 参数与精确语义 |
| --- | --- |
| `list [TOOL]` | 列出带完成标记的本地版本；无参数时包括全部已注册 backend 和磁盘上发现的 inventory 型动态工具，包括 GitHub、Cargo 与 Go command 工具 |
| `list-remote TOOL [FILTER]` | 列出远端稳定版本；可选 `FILTER` 是字符串前缀，不列预发布版本 |
| `current [TOOL]` | 显示当前目录选中的版本或选择器及来源。托管运行时找不到匹配的本地版本时，行尾会标出 `[未安装]`。落选的声明（`shadowed`/`ignored` 及原因）缩进列在下方。结构化来源诊断用 `current TOOL --sources --json`。 |
| `where TOOL[@VERSION]` | 带显式选择器（含 `21`、`21.0.12` 这类前缀或省略 build 号的版本）时，只按与安装相同的匹配规则在已安装版本中选择，选不到即报错，不读取项目当前版本；Rust 的 `@latest` 例外：存在同名登记时查询该登记，否则像裸 `rust` 一样解析当前选择；裸工具名解析当前激活版本（项目生态文件、配置、动态 shim 请求），都没有时取已安装列表最后一项 |
| `reshim` | 为所有已安装的内置及 inventory 型动态工具重新生成 shim，并协调 npm/npx 路由 |

例如项目声明 Node 20，锁文件选定了本机缺少的 20.11.1。即使装了其他 20.x 版本，
`osdk current node` 仍会显示 `node 20.11.1 (project …/osdk.toml) [未安装]`，
成功退出，不会安装工具。`npm:prettier` 这类动态包不加此标记。

用 `where node` 查看当前选中版本的安装目录，脚本要找指定版本时写
`where node@<选择器>`。卸载 Rust 时应写实际工具链名，因为没有同名登记的 `rust@latest` 在
`where` 与 `uninstall` 中采用不同回退规则。

## 临时执行

```text
osdk exec [(-t|--tool TOOL[@VERSION])...] -- COMMAND [ARG ...]
```

`-t/--tool` 可重复。osdk 先安装指定版本，再把 backend bin 和环境提供给指定命令；
不修改项目 pin，也不读取 lock。

一个 `--tool` 都不带时，命令以激活的 shell 在当前目录下会有的环境运行，不安装任何
东西。这是给没有 shell 钩子的 IDE 任务、CI 步骤和计划任务用的入口，详见
[没有 shell 钩子时](./shell#没有-shell-钩子时)，那里也介绍了导出这个环境的
`osdk env`。

**不带 `@` 时继承当前生效的 pin。** `-t java` 表示「这个项目选定的那个 Java」，按
[工作目录解析优先级](../config/tool-selection#可配置的声明优先级)向上查找
`osdk.toml`、`.tool-versions` 与惯用版本文件；只有写成 `-t java@<选择器>` 才覆盖它，
包括显式写 `@latest`。这条规则对 `install`、`exec`、`lock`、`outdated`、`upgrade`
一致。什么都没配置时才回退到 `latest`。

```bash
osdk exec --tool node@20 -- node --version
osdk exec --tool node@20 --tool pnpm@10 -- pnpm test
osdk exec -t bun@latest -- bunx vite
osdk exec -t java -- ./gradlew build   # 用项目 pin 的 JDK，无需重复写版本
```

`pnpx` 路由到受管 `pnpm dlx`，`bunx` 路由到受管 `bun x`；未声明对应 backend
会报错。包管理器调用可能在启动前执行 Registry 预检。osdk 以子命令自己的退出码
退出，不额外打印错误，因此 `osdk exec -- cargo test; echo $?` 看到的就是测试进程的退出码。

在 Unix 上，命令启动后沿用 `osdk exec` 的 PID。只向这个 PID 发送 `SIGTERM` 或
`SIGINT` 时，信号直接送达命令。如果命令被信号终止，调用方可读到终止信号，shell
通常用 `128 + 信号编号` 表示退出状态。在 Windows 上，osdk 等待命令退出并返回其退出码。

## 版本别名

```text
osdk alias set TOOL NAME TARGET
osdk alias list [TOOL]
osdk alias unset TOOL NAME
```

```bash
osdk alias set node maintenance 20
osdk alias set node default maintenance
osdk alias list node
osdk use node@default
osdk alias unset node maintenance
```

CLI 始终在用户全局配置中编辑别名；项目也可手写 `[alias.tools.<tool>]` 并覆盖同名
全局别名。别名可以链式引用，但循环会被拒绝。名称不能留空、包含空白或 `@`，
也不能使用 `latest`、`current`、`stable`、`system`、`lts`、`lts/*`、
`lts-latest` 以及任何 `lts/`、`lts-` 前缀。`alias set` 还会拒绝形如版本号的名称
（`20`、`v20`、`20.1`），否则它会在所有地方把该版本重定向；`alias unset` 删除不存在的
名称时报错。工具别名会规范化后保存，例如
`nodejs` 保存为 `node`。

这类别名只替换**版本请求**：`install`、`use`、`uninstall`、激活、shim 选择与全局
npm 工具解析版本时都会展开它；它不会给可执行文件改名，也不会复制一份安装。
`[alias]` 作为类别命名空间是为将来的 `alias.shell` 等能力预留的，目前只实现
`alias.tools`，写入未知类别会明确报错。

## 工具名别名

| 输入 | 规范 backend |
| --- | --- |
| `nodejs` | `node` |
| `py`, `cpython` | `python` |
| `jdk`, `openjdk` | `java` |
| `golang` | `go` |
| `rustup` | `rust` |
| `mvn` | `maven` |
| `kotlinc` | `kotlin` |

下一步可阅读[项目与配置](../config/files)，把个人命令变成可共享的项目环境。

使用[来源诊断](../config/tool-selection#inspect-sources)查看支持、存在、缺失和不适用类型及有效排序；默认检查不执行系统工具。
