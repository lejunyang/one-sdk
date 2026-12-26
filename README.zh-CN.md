# osdk — 一站式 SDK 管理器

**简体中文** · [English](README.md) ·
[中文文档](https://lejunyang.github.io/one-sdk/) ·
[版本发布](https://github.com/lejunyang/one-sdk/releases)

osdk 为 Windows、macOS 和 Linux 项目提供一个统一管理语言运行时、包管理器、
开发工具与模型快照的 CLI。你可以用它：

- 用一套命令安装并切换完整的项目工具链；
- 为团队和 CI 保存区分平台且可复用的项目锁定结果；
- 自动选择响应更快的 SDK 镜像和依赖 Registry；
- 在网络不可用时复用已下载的元数据与产物；
- 像管理开发工具一样管理 Hugging Face、ModelScope 和精确 Civitai LoRA 版本快照；
- 检查 Docker、containerd、Buildx、OCI Registry、mirror 测速/计划与原生缓存，并按需
  安全应用 mirror 配置、直接拉取镜像或确认严格限定范围的原生清理；
- 把只读或第三方目录绑定为 osdk 项目，配置与锁集中存放在你自己的配置目录，不改动项目文件；
- 使用中文或英文查看存储、缓存、生效版本和环境诊断。

从[快速上手](site/guide/start/quick-start.md)开始，或浏览按功能分组的
[使用指南](site/guide/index.md)。

## 安装

Linux 和 macOS：

```bash
curl --proto '=https' --tlsv1.2 -sSf \
  https://raw.githubusercontent.com/lejunyang/one-sdk/main/install.sh | sh
```

Windows PowerShell：

```powershell
irm https://raw.githubusercontent.com/lejunyang/one-sdk/main/install.ps1 | iex
```

安装器会下载最新版本并用 `SHA256SUMS` 校验。Linux 上检测到 glibc 2.31 或更新版本时
选择 GNU 包，否则自动选择完全静态的 musl 包；显式 `--target` 可以覆盖。随后安装器检测本机
已有的 shell，询问需要配置哪些，并让你确认或修改 osdk 存放配置、数据和缓存的位置。被选中的
shell 会写入
这些环境变量和 `osdk activate`，新开的 shell 即可直接使用。Windows 上还会激活当前
会话；Unix 上加 `--print-activation` 并 eval 其输出，即可激活正在使用的 shell：

```bash
eval "$(sh install.sh --print-activation)"
```

需要指定版本或安装目录时，先下载脚本再执行：

```bash
curl -sSfLO https://raw.githubusercontent.com/lejunyang/one-sdk/main/install.sh
sh install.sh --version 0.0.1 --install-dir "$HOME/bin"
```

```powershell
Invoke-WebRequest `
  https://raw.githubusercontent.com/lejunyang/one-sdk/main/install.ps1 `
  -OutFile install.ps1
.\install.ps1 -Version 0.0.1 -InstallDir "$HOME\bin"
```

每个交互项都有对应参数，因此无人值守安装不会卡住：

```bash
sh install.sh --shells bash,zsh --config-dir ~/.config/osdk --accept-defaults
sh install.sh --no-modify-shell   # 只安装二进制
```

```powershell
.\install.ps1 -Shells pwsh -AcceptDefaults
.\install.ps1 -NoModifyShell
```

如果本机已有 Rust，也可以运行 `cargo install osdk-cli --locked` 安装主命令 `osdk`。
需要包含 `osdk-shim` 的完整两程序安装时，仍推荐使用 Release 安装器。

如果 GitHub 下载较慢，可以通过可信代理同时获取安装脚本和 Release：

```bash
curl --proto '=https' --tlsv1.2 -sSf \
  https://gh-proxy.com/https://raw.githubusercontent.com/lejunyang/one-sdk/main/install.sh |
  OSDK_DOWNLOAD_BASE_URL=https://gh-proxy.com/https://github.com sh
```

装好之后 osdk 可以自行更新，不需要再跑一遍安装脚本：

```bash
osdk self upgrade --dry-run   # 看看有什么可用版本
osdk self upgrade             # 下载并替换当前安装
```

自身升级的下载由当前已安装版本执行；如果旧版本有进度显示问题，修复会在升级后的下一次运行生效。

两个程序会一起替换，下载内容会做校验和比对；Linux 自更新会保持已经安装的 GNU 或 musl
ABI。更新源与工具下载一样会做测速，因此 GitHub 镜像更快时会自动走镜像；
`osdk source test self` 可以看到实测结果，
`osdk source pin self <id>` 可以固定选择。

PATH 设置、安装器参数、源码构建和校验方式见
[安装指南](site/guide/start/installation.md)。

### GitHub Actions

仓库也提供 composite setup Action：安装并校验 osdk Release，恢复共享工具/包缓存，
按 lock 初始化项目工具与应用依赖，并把选中的环境导出给后续 step：

```yaml
- uses: actions/checkout@v4
- uses: lejunyang/one-sdk@main
```

生产 workflow 请固定到 Release tag 或完整 commit SHA。CI 安全默认值、全部参数、缓存 key、
monorepo 与严格离线/checksum 用法见 [GitHub Actions](site/guide/project/github-actions.md)。

## 快速开始

机器上已有 Node.js、Go、Python 或 Java？离开选择了版本的项目后，
已有的 shim 可以执行原 PATH 上的同名命令。设置
`OSDK_SHIM_HOST_FALLBACK=0` 可要求 shim 选定版本。
[无版本声明时使用已有工具](site/guide/config/tool-selection.md#unselected-shims)。

```bash
# 安装多个运行时，并发执行下载。
osdk --jobs 4 install node@20 python@3.12 go@1.22

# 设置用户级默认版本。
osdk use -g node@20

# 为当前项目固定版本。
osdk use python@3.12

# 查看当前目录选用的运行时，缺少的版本会标出 [未安装]。
osdk current

# 启用按目录自动切换。
eval "$(osdk activate bash)"

node --version
python --version
```

每个 osdk 下载在带名称的同一行更新进度，并发下载各占一行；未知大小时显示已下载字节。
使用 `--quiet` 可隐藏进度输出。

Shell 激活也支持 zsh、fish 和 PowerShell。切换项目或运行 `osdk deactivate` 时，
原 PATH 上的目录（包括预先配置的 shims）会留在原处。从已激活的 Zsh 启动子 shell 后，
刷新和停用也会保留你对无关 PATH 目录的删除。
如果使用 Zsh 的 `path` 自动去重，请先开启再激活。激活后才启用，可能导致原有目录无法恢复。
Fish 激活和撤销在可选保存变量已不存在时仍成功返回。已配置的工具若尚未安装，激活会提示一次并照常激活其余工具，
不会静默回退到系统可执行文件。需要完整命令说明时，运行 `osdk --help` 或
`osdk <command> --help`。

IDE、CI 步骤、容器和计划任务不会运行 shell 钩子。持久 PATH 上的 shim 已经能让它们
用上正确的版本；如果还需要环境变量（`JAVA_HOME`、`ANDROID_HOME`、缓存目录），可以
导出激活的 shell 会有的环境，或者直接在这个环境里运行命令：

```bash
osdk env > .env                    # dotenv，给 IDE 或 `docker --env-file`
osdk env --format json             # 另有 bash、zsh、fish、powershell
osdk exec -- ./gradlew build       # 不带 --tool：使用当前目录自己的选择
```

在 Unix 上，构建命令启动后，CI 可以向 `osdk exec` 的 PID 发送
`SIGTERM` 或 `SIGINT` 来取消构建命令。

更新全局选择的工具时，显式指定 `@latest`：

```bash
osdk use -g github:lejunyang/ai-auto-desktop@latest
```

按已有全局约束升级指定工具或全部全局工具：

```bash
osdk upgrade -g github:lejunyang/ai-auto-desktop
osdk upgrade -g aad                 # 归属唯一的受管命令
osdk upgrade -g                     # 全部全局选择
```

全局升级更新用户 lock，保留全局版本约束和选项，并忽略当前项目。也可以传已安装全局工具
提供且归属唯一的命令，如 `aad`；多个工具提供同名命令时报错并列出候选。工具名与配置别名
优先。这也适用于 Cargo、Go、PyPI、Conda、HTTPS 制品和声明式工具；
修改约束继续用 `use -g TOOL@VERSION`。

显式浮动版本选择器会先解析当前符合约束的版本，再判断是否需要安装；目标精确版本已安装时
直接复用。裸 `use` 可以复用本地版本；`install --force` 用于重装或修复指定版本。

## 场景：让项目工具链可复现

在仓库中固定工具。普通项目级 `use` 会安装工具并同时更新 `osdk.toml` 与当前平台的
`osdk.lock`；其他开发者或 CI 再用 `install` 复现。如果当前平台还没有 lock 区段，
无参数 `install`/`lock` 会继承其他平台一致且满足当前声明的版本，再为本平台重新解析
artifact 与 checksum。如果已有结构化工具被 `when`
排除在当前平台之外，`use tool@VERSION` 只更新它的版本，并保留 `when`、`lazy` 与
backend 选项；它不会在错误的平台安装工具，也不会为该平台写 lock：

```bash
osdk use node@20
osdk use python@3.12
osdk use go@1.22
osdk install
```

只在偶尔执行的工作流中使用的工具可以声明为 `lazy = true`。裸 `osdk install` 会跳过
它们；需要完整安装配置工具集时使用 `osdk install --include-lazy`。显式点名的
`osdk install cargo:release-tool` 始终会安装。

检查符合约束的新版本，或者临时运行命令而不修改项目固定版本：

```bash
osdk outdated
osdk upgrade
osdk exec --tool node@20 -- node --version
```

手工编辑 `[tools]` 后，或只想解析而不安装时，再运行 `osdk lock`。它只把项目自己声明的
工具写进 `osdk.lock`，用户全局配置里的固定版本不会进去，
因此这份 lock 可以放心提交、在别人机器上复现。要连全局工具一起锁，就把它写进项目配置，
或者用 `osdk lock <tool>` 点名。

需要不可变的 Rust 环境时，请固定明确版本或带日期的 toolchain；`stable`、`beta`、
`nightly` 等 rustup 浮动 channel 写入 lock 后仍会随上游更新。

osdk 也能读取已有的 `.tool-versions`、`.nvmrc`、`.node-version`、
`.python-version`、`.java-version`、`go.mod`、`rust-toolchain.toml`，以及
`package.json` 中的 Node 版本声明。
纯数据声明式 backend 与内置归档 backend 共用锁定产物 URL、checksum、下载缓存和
离线重装路径，并且可以声明工具链所需的环境——C/C++ 交叉编译器是通过 `CC`、
`SYSROOT` 等变量而非仅靠 `PATH` 被构建系统找到的——osdk 会在该版本激活时导出这些
变量。
对 osdk 自有的动态 `npm:<package>`、`cargo:<crate-or-https-url>`、
`go:<module-or-command-path>`、`conda:<package>`、`pypi:<project>` 与 `github:owner/repo` 安装，会改变选择或构建结果的选项与
受管 runtime 依赖也属于安装身份。
osdk 用 `.osdk-install.json` schema 1 记录该身份，并把每个
`b3-v2:` 身份放入独立的指纹化安装根，因此同一 backend/version 的多个身份可以共存。
复用、activation、shim、`where`、`uninstall` 与 `reshim` 都只选择配置精确匹配的身份。旧
`.osdk-tool.json` 只用于识别遗留状态，绝不会被复用或执行。

如果 GitHub 发布包里同时有 `bin/tool.exe` 和 `dist/tool.exe`，可用 `-o bin=bin/tool.exe` 选择前者，
或用 `-o bin=dist/tool.exe -o rename=mytool.exe` 为后者指定不同的命令名。

指南：[项目工具链](site/guide/config/files.md) ·
[锁文件与环境复现](site/guide/project/lockfiles.md)

## 场景：不改动项目目录也能管理项目

有些目录不能随便改——只读检出的第三方仓库，或者你希望把配置集中托管在自己
配置目录里的项目。把目录绑定为外置项目即可：osdk 把 `osdk.toml` 与
`osdk.lock` 存在 `$OSDK_CONFIG_DIR/projects/` 下，命令从当前目录向上查找时
自动命中。

```bash
osdk project add ~/repos/third-party-app  # 精确绑定该目录，不猜 Git 根
osdk project show .                        # 该目录实际走哪份配置
osdk use node@20                           # 写进外置配置与锁
osdk project list                          # 全部绑定及状态（active / 缺失 / shadowed）
osdk project remove ~/tmp/checkout --dry-run
```

被绑定的目录仍是逻辑项目根：任务与 deps 照常解析并写到那里，工具配置则
留在项目之外。`osdk task add` 与 `osdk task rm` 直接改写绑定里的 `osdk.toml`，不会新建遮蔽绑定的本地配置。同一根上的本地 `osdk.toml` 永远优先于外置配置。移动或删除
绑定时只保留或删除外置目录本身——项目文件与共享工具安装都不受影响。

`project show .` 在子目录中也会报告实际选中的项目。`project add` 与
`project relocate` 的目标必须是目录。已有绑定目录内容不会被覆盖；准备新绑定
失败时，原绑定仍完整保留。
Git 仓库也支持外置配置。使用 `extends` 时，继承任务仍在声明它的目录执行，
继承文件不能越过仓库边界。

每个外置 bundle 的每个依赖 provider 仅支持一个 manifest；使用同一 provider 的独立项目应分别绑定。锁记录冲突会在运行工具前被拒绝。

指南：[外置项目配置](site/guide/project/external-config.md)

## 场景：用项目任务替代 Makefile

在 `osdk.toml` 里声明命令，然后用 `osdk run` 执行。任务默认就是伪目标，
依赖按拓扑顺序执行，工具版本由 osdk 注入——无需先激活 shell。

```toml
[tools]
"cargo:cargo-nextest" = { version = "0.9", lazy = true }

[tasks]
build = "cargo build --release"

[tasks.ci]
run = [
  "cargo fmt --check",
  { cmd = "cargo clippy -- -D warnings", ignore_error = true },
  "cargo nextest run",
  { tasks = ["doc"] },
]
depends = ["build"]
tools = ["cargo:cargo-nextest"]
```

```bash
osdk run ci
osdk task list
osdk run ci --dry-run
```

如果当前项目 TOML 已声明 `ci`，可以用 `osdk task add ci --run "cargo test"`
替换它的 `run` 字段，保留原有依赖、别名和收尾步骤。更新任务请用原名。
如果任务名与生效的别名冲突，`task add` 会拒绝写入。要修改 Windows 专用命令，
请在 TOML 中编辑 `run_windows`。

构建任务可声明 `sources` 和 `outputs` 启用增量执行。即使源文件没变，修改 `run`
命令或更换传给任务的实参也会触发重跑。使用 `freshness = "hash"` 时，
只要有一个正向输出模式匹配不到未被排除的文件，osdk 就会重跑任务。
指向现有普通文件的符号链接也算匹配。

数组里的命令依次执行、失败即停。`ignore_error` 会打印警告并继续执行。
`{ tasks = [...] }` 并行执行独立任务，等整组完成后再继续。`wait_for` 也适用于
组内成员的前置任务。shell 的 `&` 在 cmd、PowerShell 7 与 5.1 下含义各不相同。详见
[项目任务](site/guide/project/tasks.md)。

用 `[task].roots` 声明子项目，通过 `osdk run //path:task` 调用；任务的工作目录
默认是它所属的子项目目录。

`tools` 点名 `[tools]` 中的键。任何任务命令开始前，osdk 会检查完整任务图并自动安装
缺少的工具，包括 `lazy = true` 的条目。osdk 不会解析 shell 命令来猜依赖：别名、脚本
和条件命令会让这种推断不可靠。

需要分支、循环或读取子进程输出时可用内嵌 Lua；常用能力无需长前缀：
`run("cargo", "test")` 流式执行，`exec("git", "status", "--short")` 捕获输出；
`join`、`mkdir`、`copy`、`glob` 等函数避免依赖平台专属文件命令，`json.decode` /
`toml.decode` 直接处理数据文件，同时保留完整的 `osdk.*` 写法。
较长的 Lua 可以放进 `.lua` 文件并用 `file = "scripts/task.lua"` 引用；osdk 仍使用同一个内嵌运行时，
不要求系统安装 Lua，也不要求 shebang。

## 场景：从直接 HTTPS 制品安装工具

对于没有专用 backend 的工具，可以把一个精确语义化版本绑定到 HTTPS `{version}` URL
模板和发布方提供的 SHA-256。裸可执行文件可直接安装：

```bash
# 请把示例摘要替换为精确 1.2.3 制品的 SHA-256。
osdk install \
  'http:https://downloads.example.com/acme-{version}[sha256=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef,kind=file,rename=acme]@1.2.3'
```

同一 backend 也支持 `tar.gz`、`tar.xz` 和 ZIP 归档，以及明确的 `bin`/`bins`、
`subdir`、`strip-components` 和单 binary `rename` 布局选项。明文 HTTP、凭据、query、
跨源 redirect、浮动版本和缺失 checksum 都会 fail closed。联网安装并执行 `osdk lock`
该下载不使用代理；只有 DNS 返回的每个地址都通过保守的公网地址检查后才会固定使用，
并受 4 GiB 传输上限和 10 分钟 HTTP 请求 timeout 约束。归档最多 16,384 个条目，
累计声明展开大小最多 2 GiB；发布还要求至少发现一个可执行文件，Windows 只发布以
`.exe` 命名的输出。联网安装并执行 `osdk lock` 后，`osdk --offline install` 可以从精确
身份对应的缓存重放锁定 URL、文件名和 checksum；lock 本身不包含制品字节。

指南：[直接 HTTPS 制品](site/guide/tools/http-artifacts.md)

## 场景：使用包管理器并自动选择可用 Registry

可以独立安装 npm、pnpm 或 Yarn；只关心主版本或次版本时可用前缀选择最新兼容版本，
也可以让 `package.json#packageManager` 中的精确版本自动加入项目工具链。显式选择的
manager 优先于 Node 随附的 Corepack launcher：

```bash
osdk install npm@11
osdk install pnpm@9
osdk install yarn@4
```

`osdk doctor --verify` 会检查独立安装的 npm、pnpm 和 Yarn 的启动脚本。
如需重建脚本，按原工具名和版本重装，例如 `osdk install --force npm@11.5.2`。

如果选中的 Node 没有自带 `corepack`，可用 `npm install -g corepack@<version>` 安装。
`corepack` shim 会用选中的 Node 运行这个包。切到无版本声明的目录时，shim 可以
运行原 PATH 上已有的 `corepack`、`pnpm` 等命令。

在包管理器进程启动前，osdk 可以为 npm、pnpm、Yarn、Bun 和 Deno 选择健康的
已配置 Registry。用以下命令检查当前选择：

```bash
osdk registry test
osdk registry test pnpm
```

显式 Registry 参数、环境变量、私有 Registry 和包管理器原生配置始终由你控制。

指南：[包管理器与 Registry 选择](site/guide/tools/package-managers.md)

## 场景：添加 npm 发布的开发工具

给包名加上 `npm:` 前缀，即可与 npm 包管理器本身区分。在 Node 项目中，`use` 会把包
加入最近的 `package.json`，保留它已有的依赖区段（否则默认写入
`devDependencies`），并在 Shell 激活后提供项目本地命令。激活只会暴露由 osdk 筛选、
且属于已配置包的已校验命令，不会把整个项目 `node_modules/.bin` 加入 PATH：

```bash
osdk use npm:prettier@3
eval "$(osdk activate bash)"
prettier --check .

# 不采用自动选择时，显式指定安装器。
osdk use npm:eslint@9 -o installer=pnpm

# 安装用户级工具，不修改当前项目。
osdk use --global 'npm:@antfu/ni@0.21.12' -o installer=npm
osdk where --global 'npm:@antfu/ni'
osdk uninstall --global 'npm:@antfu/ni@0.21.12'
```

项目 `use` 会遵循最近的 `package.json` 以及唯一一个兼容的现有原生 lock；自动选择依次
参考项目声明的 `packageManager`、现有原生 lock 的归属安装器，最后才使用配置的默认值，
也可以用 `installer=npm`、`installer=pnpm` 明确选择。默认值可通过 `config.toml` 中的
`settings.npm.default-installer` 或 `OSDK_NPM_DEFAULT_INSTALLER` 设置，它只在项目自身
没有任何声明时生效。Shell 激活只会暴露由可信项目配置选中、且通过校验的包命令，
不会加入项目的整个 `node_modules/.bin`。当前目录向上没有 `package.json` 时，本地 `use`
保留原有的 osdk 隔离安装与 shim 行为。生成的 `.osdk/npm-bin/` 是本地派生状态，通常应
加入版本控制忽略规则。请把包管理器的原生 lock 与 `osdk.lock` 一起提交；后者不能替代
传递依赖图。

全局 `npm:` 工具在隔离环境里匿名安装，已有 npm 登录配置不会阻断安装，也不会被删除或导入凭据。
用户 npmrc 里的 `registry`（包括公司内网源）照原地址使用，不换成公共源；源要求登录时安装会失败并说明原因。
该隔离路径仍不支持 scope 路由。要给全局安装单独指定源，在用户配置里写 `[registries.npm] default` 并设 `[settings.precedence] npm = "osdk"`。

`osdk install npm:<包名>` 的项目隔离安装也会匿名使用 npmrc 里的 registry
查版本和安装。源要求登录时，可显式指定 osdk 自定义源。

直接调用托管 npm、未加载 shell 激活时，也默认使用共享目录。升级后运行一次
`osdk reshim` 可更新已有 Node/npm 安装的默认值；仍支持显式覆盖 npm prefix。

Node 版本目录中的旧全局命令需迁移后再发布托管 shim；共享 npm 目录中的命令继续可用。
两份副本共存时，Node 子进程优先使用共享目录中的普通命令。npm、pnpm 或 Yarn 的 shim
选中系统安装并搭配受管 Node 时也适用。选中的 Node 自带的运行时命令仍优先于共享目录里的同名命令。

命令发生冲突时，`osdk reshim` 仍重建其他入口，最后列出全部冲突及来源路径，并返回非零退出码。

旧全局包若仍在 Node 版本目录，`osdk doctor` 会列出版本与位置。先用
`osdk node migrate-packages --from VERSION --to-global` 预览。用 `--keep-shared --package NAME`
保留共享版本并清理旧副本；单独用 `--package NAME` 则用 Node 里的版本替换共享版本。
确认计划后加 `--apply`。原生或含安装脚本的包默认跳过并保留源副本；
用 `--package NAME --allow-scripts` 显式纳入，确认预览后再加 `--apply`。预览列出替换版本，
执行时显示进度和结果，不重复选择提示。未选中的本地包链接保持原样。

托管 `npm i -g` 等命令使用共享全局目录，因此切换 Node 不会删除包文件。
经 osdk shim 运行的受支持 JS 包管理器会在退出后对账全局命令入口，
快速卸载后重装也会恢复入口。全局命令使用
所选运行时，不要求另装独立 npm；项目外可主动用 `osdk use --global node@22`
设置默认版本。缺少运行时会给出提示，不会任取一个已安装版本。
`osdk reshim` 也能发布原生 Cargo/Go 应用，不要求选择编译器。native addon、
固定宿主的 wrapper 与 Python 环境仍有运行时兼容要求。系统管理器与原生输出覆盖
保留各自位置，详见[全局安装边界](site/guide/tools/package-managers.md#全局安装自动纳管)
及[环境变量](site/guide/config/tool-environment.md)。

npm shim 会读取用户 npmrc 中的 `global=true`。需要在项目内安装时，用 `--no-global` 覆盖它。

全局 npm/pnpm 安装或更新后，osdk 会提示被拦的
`preinstall`/`install`/`postinstall` 脚本，以及缺失或异常的 bin 文件。
提示会给出包名和所选管理器版本可用的修复办法。`osdk doctor` 检查已安装的全局包。
受控 `osdk use/upgrade -g npm:PKG` 也会给出这些提示，修复建议使用
`-o allow_builds=true` 等 osdk 选项。osdk 不修改 npmrc、不自动放行或运行脚本，
也不改变被包装命令的退出码。详见[全局安装脚本被拦时](site/guide/tools/npm.md#全局安装脚本被拦时)。

`osdk uninstall npm:prettier@3.6.2` 只删除隔离副本，保留全局命令、用户配置和用户锁文件。
同版本匹配多份时可指定安装器，例如 `osdk uninstall 'npm:prettier[installer=npm]@3.6.2'`。
查询或删除全局安装用 `where --global` 或 `uninstall --global`。全局卸载还会清理对应的配置、
锁条目和不再有其他工具使用的 shim。项目依赖仍由项目包管理器维护。

指南：[npm 开发工具](site/guide/tools/npm.md)

## 场景：安装项目自己的应用依赖

`install` 装的是工具，`deps` 装的是项目自己的依赖清单：`[tools]` 把包管理器准备好，
`deps` 再驱动它读 `package.json`，把整份依赖闭包装进项目。要增删单个依赖，仍然用
`osdk install npm:<包名>`。

在 `osdk.toml` 里声明一个 provider，然后运行：

```toml
[deps.pnpm]          # Node：npm / pnpm / yarn / bun
# [deps.go]          # Go / Rust / Deno：go、cargo、deno
# roots = ["apps/*"]  # monorepo：显式声明子项目，绝不盲扫
# [deps.uv]          # Python：pyproject.toml + uv.lock
# [deps.pip-requirements]   # Python：requirements.txt（解析传递依赖；不作冻结承诺）
```

```bash
osdk deps --list            # 列出探测到的 provider 与新鲜度
osdk deps --dry-run         # 打印将要执行的命令，不执行
osdk deps                   # 兑现整份清单
osdk deps --verify          # 按包管理器自己的收据校验已装环境
osdk deps pnpm --verify     # 逐文件校验采用默认安装布局的 pnpm 9 或 10 项目
osdk deps npm               # 当前工作目录最近的 npm 项目
osdk deps //:npm            # 只处理配置根
osdk deps //apps/api:npm    # 只处理指定子项目
```

独立子项目无需 `osdk.toml`，在根目录统一声明即可：

```toml
[deps.projects."apps/web".pnpm]
timeout = "5m"
[deps.projects."apps/api".pip-requirements]
auto = false
```

先用 `osdk deps --list --all --explain` 查看项目与命令，再用 `osdk deps` 一键初始化。`auto = false` 保留显式安装；`disable` 移除 provider。pnpm/uv 原生 workspace 只在共享根安装一次，选择成员时会说明扩大的覆盖范围。独立子配置可用 `extends = "../../osdk.toml"` 显式继承。

覆盖命令支持 argv 数组，例如 `run = ["pnpm", "install", "--offline"]`，需要 trust，且不能保证 frozen 或禁脚本。覆盖命令运行包管理器时仍使用 osdk 选中的源，除非命令本身或其 `env` 显式指定了源。包源统一使用 `registries`，`[settings.precedence]` 支持工具声明来源排序、可选冲突报错，以及分生态的包源优先级；用 `osdk current TOOL --sources --project DIR` 检查适用来源、缺失声明及有效排序，自动化可加 `--json`；选择器和缓存覆盖见[工具环境变量](site/guide/config/tool-environment.md)；旧 deps 包源字段已移除。显式输入/输出路径属于声明文件（如 `sources = ["apps/api/package.json"]`）。workspace、继承与迁移细节见[依赖指南](site/guide/project/deps.md)。 设置 `tool_order=["system","osdk"]` 可主动使用已有 PATH/home 工具，默认仍保持托管选择。见[系统工具支持范围与示例](site/guide/config/tool-selection.md#system-tools)。



声明之后不必每次手动调用：裸跑 `osdk install`、`osdk run <任务>`、`osdk exec`
之前，osdk 会先比对清单哈希，过期才兑现。命中时跳过安装。
深度校验可用 `osdk deps --verify`。安装指定工具（如 `osdk install node@22`）不会触发依赖安装。
单次跳过用 `--no-deps`，关闭某个 provider 的自动安装用 `auto = false`：

```bash
osdk run dev                # 依赖过期就先兑现，再跑任务
osdk run dev --no-deps      # 这一次不要
```

`pip-requirements` 会用 `uv pip install -r` 解析完整传递闭包；顶层
`requirements.txt` 不会被当作精确 lock 或同步集合。在 CI 中使用 `--frozen` 时，
需要已有原生锁文件，且包管理器必须能够沿用这份锁完成安装。

```bash
osdk deps --frozen
```

在 Cargo 工作区中，`osdk deps //crates/demo:cargo --frozen --no-install-tools`
沿用 Cargo 选定的工作区锁，默认是根目录的 `Cargo.lock`。成员目录残留的锁不影响归属。
使用 `--no-install-tools` 前先安装或链接 Rust。独立 crate 已提交 `Cargo.lock` 时，
首次运行 `osdk deps --frozen` 可以自动准备 Rust。

`osdk deps //packages/web:npm --frozen` 遇到自带锁的 npm 成员时，在成员目录独立安装。
同目录优先用 `npm-shrinkwrap.json`，其次用 `package-lock.json`。没有本地锁时，
使用最近的、在 `workspaces` 里声明了它的祖先的根锁，搜索止于有效 `osdk.toml` 所在目录。

共用根锁的成员可以合并安装，前提是 npm 设置一致。改选其他成员时，npm 可能清空上次安装。
请先装共享工作区，再单独安装自带锁的成员。重装工作区前，把独立安装的产物移到别处，
避免被 npm 清除。嵌套工作区的用法见[依赖指南](site/guide/project/deps.md)。

默认不运行任何依赖的构建或生命周期脚本。需要时按 provider 显式打开，这一项需要你
批准配置：

```toml
[deps.pnpm]
allow_build_from_source = true
```

包管理器没装时，`deps` 会走 osdk 平常那条工具安装链自动装上，并装进 osdk 的隔离
目录而非你的项目。CI 里想让工具只来自显式的 `osdk install`，可以关掉自动获取：

```bash
osdk deps --no-install-tools
```

没有 `[deps]` 段时，`osdk deps` 只列出清单和候选 provider，能确定唯一归属时会给出
配置建议，不会安装依赖。

指南：[应用依赖](site/guide/project/deps.md)

## 场景：从 Cargo 安装 Rust CLI

先选择一个精确的受管 Rust 版本，再按精确版本、最新稳定版或数字前缀安装 crate：

```bash
osdk use rust@1.91.1
osdk use cargo:ripgrep@14.1 -o features=pcre2 -o locked=true
eval "$(osdk activate bash)"
rg --version
```

Cargo 工具会拒绝浮动或本地链接的 Rust toolchain。Registry 请求使用
`cargo:<crate>`；HTTPS Git 请求使用 `latest`、`tag:<ref>`、`branch:<ref>`，或者不可变的
`rev:<40 位小写十六进制>` selector：

```bash
osdk use \
  'cargo:https://github.com/BurntSushi/ripgrep.git@rev:0123456789abcdef0123456789abcdef01234567'
```

支持的构建选项包括 `features`、`default-features`、`bin`、`locked`（默认 `false`），
以及仅限 Git 的 `crate`。完整且身份精确匹配的安装可以离线复用，但 Cargo lock 不包含
全新离线构建所需的完整 source graph。Registry 版本记录为 `version-only`，完整 Git
revision 记录为 `immutable-revision`，Git HEAD/tag/branch 则记录为 `floating-ref`。

安装 Registry crate 时，osdk 会使用 Cargo home 中配置的匿名 sparse 替换源。
源要求登录时，请显式指定 osdk 自定义源。

指南：[Cargo 开发工具](site/guide/tools/cargo.md)

## 场景：从公司 Conda 频道安装

在 Conda 配置里指定公司频道后，`osdk install conda:<包名>` 会用这些频道查版本和安装。
用户与环境配置里声明的频道会合并，公司频道不会被后读的列表丢弃。
详见 [Conda 工具](site/guide/tools/conda.md)。

## 场景：安装 Go command package

区分 Go runtime 与 Go command 命名空间，再使用精确的受管 Go toolchain 安装命令：

```bash
osdk use go@1.24
osdk use go:golang.org/x/tools/gopls@0.20.0
eval "$(osdk activate bash)"
gopls version
```

`go:` 支持 module 或嵌套 command path、`latest`、数字前缀、精确语义版本和规范伪版本。
`tags` 与受限 `env` 会参与身份；支持 `CGO_ENABLED=0`，在 C toolchain 能纳入身份绑定前
拒绝开启 cgo。osdk 会选择并记录一个 Go proxy，以 staged `GOBIN` 只调用一次精确受管
`go`，module/build cache 留在 osdk cache 根中。紧凑的 schema 4 lock 记录 proxy、module
root 与精确 Go runtime，不记录传递 module graph；因此可离线复用精确匹配的完整安装，
但不能进行全新离线构建。固定 Go 工具源后仍可复用来源匹配的完整安装；
`osdk --offline install go:<module>@latest` 可直接选择它，无需缓存的 proxy metadata。
已有版本分别使用不同 Go runtime 时，选择与当前 runtime 匹配的最高版本；同样匹配时，1.10.0 优先于 1.9.0。精确锁回放仍使用锁定版本。

在线运行 `osdk install` 时，即使 Go 工具已经安装，也会核对当前代理及私有模块设置是否与锁文件一致。

Go 工具安装保留 `HTTP_PROXY`、`HTTPS_PROXY` 和 `NO_PROXY`（含小写形式）。

指南：[Go 开发工具](site/guide/tools/go.md)

## 场景：带令牌安装 GitHub Release

设置 `OSDK_GITHUB_TOKEN`、`GITHUB_TOKEN` 或 `GH_TOKEN` 时，
`osdk install github:owner/repo` 默认绕过内置镜像。
显式自定义 relay、catalog 与制品地址仍可访问，不会收到 GitHub 令牌。
明确选择 `github` 官方源时，Release 查询与下载只走官方路由。
详见 [GitHub Release](site/guide/tools/github-releases.md)。

## 场景：使用各语言生态

各生态使用一致的命令风格，具体 backend 的能力说明见对应指南；需要生态专属操作时，
使用对应的扩展命令。

### Node.js

```bash
osdk install node@20 -o corepack=true
osdk lock node@20 -o arch=arm64
osdk node migrate-packages --from 20.19.0 --to 22.17.0
osdk node migrate-packages --from 20.19.0 --to 22.17.0 --apply
```

Node 归档必须包含非空的命令文件。Windows 上是 `node.exe`，Unix 上是当前用户有权执行的 `bin/node`。
离线安装也会检查。

迁移失败且回滚成功时，目标版本会保留原有的全局 npm 包，包括本地链接和从本地 tarball 安装的包。
如果回滚也失败，请查看错误消息里的备份路径。

### Python

```bash
osdk install python@3.14
osdk install python@cpython-3.14+freethreaded
osdk install python@pypy-3.11
osdk python find
osdk python find pypy-3.11
```

### Java 与 JVM 工具

```bash
osdk install java@21
osdk install java@21 -o package-type=jre
osdk install java@21 -o distribution=zulu -o package-type=jdk
osdk install maven@3.9.16 "gradle@=9.3.1" kotlin@2.4.10
```

### Go

```bash
osdk install go@1.22
osdk use go@1.22
osdk exec --tool go@1.22 -- go version
```

### Rust

```bash
osdk install rust@stable -o profile=minimal -o components=clippy,rustfmt
osdk rust component add rustfmt --toolchain stable
osdk rust target add x86_64-pc-windows-gnu --toolchain stable
osdk rust check --repair
```

在项目的 `[tools]` 中设置 `rust = "stable"`，即可使用稳定渠道。
在 GNU Linux 上，也可用 `osdk install rust@stable-gnu -o targets=wasm32-unknown-unknown`
为同一套工具链补装交叉编译目标。

用 `osdk rust override import PATH` 把隔离 rustup 的目录覆盖写入从 `PATH` 向上找到的最近 osdk 项目配置。省略 `PATH` 时从当前目录开始。导入要求已有项目配置。

Rust 的 source probe 只负责排序；安装 toolchain、component 或 target 时，rustup 会按序尝试全部候选源。首选镜像缺少精确版本或下载失败时会自动回退。

### Zig

```bash
osdk install zig@latest
osdk exec --tool zig -- zig version
```

Zig 自带 libc（musl、多个 glibc 版本、mingw-w64、wasi-libc），因此装一份就能把
C / C++ 交叉编译到多个目标，无需为每个目标准备 sysroot：

```bash
osdk exec --tool zig -- zig cc -target aarch64-linux-musl -o hello hello.c
osdk exec --tool zig -- zig cc -target x86_64-windows-gnu -o hello.exe hello.c
```

指南：[运行时与生态工作流](site/guide/runtimes/overview.md)

## 场景：管理 Android SDK

直接从 Google 仓库安装 Android SDK 包（NDK、`adb`/`fastboot`、build-tools 等），
并通过传参接受所需协议，因此在 CI 中也能无人值守运行：

```bash
# 先看协议内容，再决定是否接受
osdk android licenses show android-ndk@29.0.14206865

# 显式接受后安装
osdk install android-ndk@29.0.14206865 -o accept-licenses=true
osdk install android-platform-tools@37.0.1 -o accept-license=android-sdk-license

# 使用工具
osdk exec -t android-platform-tools@37.0.1 -- adb devices

# 把接受记录交给 Gradle 复用
osdk android licenses export --sdk-root /path/to/sdk
```

导出会保留目标 SDK 已有的许可摘要，只补充缺少的摘要。目标指向托管 SDK 时，
osdk 会提示无需导出。

osdk 不会替你接受协议：未传接受选项时，安装会在下载任何内容之前停止。
可用包族为 `android-ndk`、`android-platform-tools`、`android-build-tools`、
`android-cmdline-tools`、`android-cmake`、`android-platforms`、
`android-emulator`、`android-sources`、`android-system-images`。包族命令重名时，
R8 启动器归 `android-build-tools`，`lld` 归 `android-ndk`；其他重复命令仍会报错。

`android-platforms` 与 `android-sources` 的版本形如 `android-37.2`，`latest` 取最新的
稳定 API 级别。预览版需要按名字显式指定：Google 把 `android-37.2-beta3`、
`android-CANARY` 这类构建**发布在稳定通道上**（`channelRef` 为 `channel-0`），osdk 依据
清单里的 `<codename>` 与 `<beta-api-level>` 识别它们，因此默认的
`prerelease = if-explicit` 策略仍能把它们挡在 `latest` 之外。

同一家族里 `android-36` 与 `android-36.1` 是两个不同的 API 级别，名字本身看不出这一点，
所以 `osdk list-remote` 会标出每个候选的真实 API 级别：

```bash
osdk list-remote android-platforms
# android-36-ext19 (API 36x)   <- ExtensionLevel 19 的 side-by-side 扩展包
# android-36 (API 36)
# android-36.1 (API 36.1)
```

需要「就是这一个、不接受任何回退」时，用 `=` 精确锁定：

```bash
# 恰好 API 36，不会漂移到 36.1
osdk install "android-platforms@=android-36"
```

模拟器系统镜像同样如此，并且包声明的依赖会随之一起安装——安装镜像时会带上它
所需的 `android-emulator`：

```bash
# 浏览可用镜像（各厂商与设备形态都在同一份列表中）
osdk list-remote android-system-images

# 安装镜像时会一并安装它依赖的模拟器
osdk install "android-system-images@android-35;google_apis;x86_64" \
  -o accept-licenses=true
```

模拟器只接受包含 `platform-tools` 的 SDK 目录，因此创建 AVD 前也要安装它。
osdk 会把所有 Android 包组织成 Google 工具所期望的那一套目录结构，且不会重复
存储任何一个包。

用镜像创建并运行虚拟设备：

```bash
osdk android avd create pixel-35 --image "android-35;google_apis;x86_64"
osdk android avd list
emulator -avd pixel-35
```

设备存放在 osdk 的数据目录下，emulator 与 `avdmanager` 会被自动指向该目录，因此在
已激活的 shell 里直接执行 `emulator -avd pixel-35` 即可，无需手动导出任何变量。

设备定义由 osdk 自己写出，而不是调用 `avdmanager`——后者在这套布局下无法工作：
它靠检视自身路径来定位 SDK，因而找高了一层，而 `create avd` 又没有可纠正它的
参数。即便它创建成功，写下的镜像路径也是相对的，在这里会解析到错误的目录。

查看 Google 自家工具能看到什么，以及重建它们读取的索引：

```bash
osdk android sdk-root show
osdk android sdk-root repair
```

升级 osdk 后值得跑一次 `repair`：早先版本装下的包没有索引文件，于是
`sdkmanager` 能列出它们，而 `avdmanager` 会报 `Package path is not valid`。

osdk 把每个 Android 包链接进 Google 工具期望的那套目录布局（Windows 上是
junction），载荷只存一份。卸载时会先删链接再删载荷——顺序相反会留下悬空链接，而它
对模拟器和 Gradle 的存在性检查依然回答"在"。`sdk-root show` 会报告悬空链接，
`repair` 负责清除。

`platform-tools`、`emulator` 这类共享名只有一个入口，指向最后安装的版本。卸载旧版本时，
只移除指向该版本的入口；仍指向另一个已安装版本的入口会保留，SDK 根下的 `adb` 继续可用。
只有卸载入口所指向的那个版本时，入口才会被清掉。

Android 包本身不含 JDK，因此 `sdkmanager`、`avdmanager`、`d8` 等基于 jar 的工具
会在你未自行设置 `JAVA_HOME` 时使用 osdk 管理的 `java`（由 osdk 激活导出的旧值会按当前
目录重算，不会让一个项目的 JDK 驱动另一个项目）。用 `osdk install java` 装一个即可。

指南：[Android SDK 工具](site/guide/runtimes/android.md)

## 场景：固定模型快照

从 Hugging Face、ModelScope 或精确 Civitai LoRA 版本声明并物化权重、校验快照，并获取稳定路径：

```bash
osdk model use qwen25 hf:Qwen/Qwen2.5-7B-Instruct@main \
  --include '*.json' --include '*.safetensors' --sync
osdk model use character-lora civitai:456@123 --view comfyui \
  --kind lora --family sdxl --derived-from hf:stabilityai/stable-diffusion-xl-base-1.0@main --sync
osdk model import local-style C:\models\style.safetensors --kind lora --view comfyui --json
osdk model verify qwen25
osdk model path qwen25 --stable
osdk model sync qwen25       # 单个模型
osdk model sync              # 整个项目
osdk model sync --prune      # 清理本项目已弃用的快照
osdk model show qwen25 --json
osdk model sync --dry-run --jsonl
```

`model use` 受管写入项目声明，默认不下载；`--sync` 会立即物化该模型。它还能在同一次
操作中声明消费者视图：

```bash
osdk model use flux hf:black-forest-labs/FLUX.1-dev@main \
  --include '*.safetensors' --view comfyui \
  --map unet/=diffusion_models --map vae/=vae --sync
osdk model view path comfyui
```

Civitai 的 `civitai.com` 与 `civitai.red` 都是内置官方来源。auto 模式会针对请求的精确版本探测两者；`.com` 保留兼容旧配置的 `official` source ID，`.red` 使用 `official-red`，也可显式 pin 或通过 `--source` 选择。

`model sync` 会在 source、variant、语义元数据、include 或 exclude 变化时重新解析，并复现不可变 lock。
`model sync --prune` 会保留其他项目仍在用的快照、引入项目跟踪前物化的快照和本地导入。
`model import NAME PATH` 把本地文件或目录内容寻址写入 CAS，但不创建项目声明或 lock；本地导入只在
当前机器可用，需要从原始字节重新导入。`model unuse NAME` 撤销本项目依赖并清理本项目不再使用的快照，
保留其他项目仍在用的快照。用 `--keep-snapshot` 保留快照，后续项目清理也会跳过它们。`model remove NAME` 会先报告仍在引用的项目，
随后按名称删除所有本地快照和视图。

指南：[模型快照](site/guide/ai/models.md)
## 场景：给 AI 编码 Agent 装 skill

skill 是带 `SKILL.md` 的指令包，供 Claude Code、Codex、Cursor 等 AI 编码 Agent 读取。osdk
从 GitHub 或本地路径把 skill 安装到选定 Agent 的技能目录。团队和 CI 可以用
`osdk skills sync` 复现当前平台适用的已锁定技能，并安装尚未写入锁的声明。osdk 只负责拷贝或链接，绝不执行 skill 里的脚本。

```bash
osdk skills agents                       # 看 osdk 认识哪些 Agent、各自的 skills 目录
osdk skills find agent skills             # 在 GitHub 上搜可安装的 skill（匿名，不接触 skills.sh）
osdk skills add github:vercel-labs/agent-skills --list        # 只列仓库里有哪些 skill
osdk skills add github:vercel-labs/agent-skills/skills/web-design-guidelines # 交互选择 Agent 与链接/复制
osdk skills add ./my-skills -s my-skill -a codex              # 本地源，选装指定 skill
osdk skills list                         # 已锁定的技能，项目范围还显示未锁定的安装路径
osdk skills sync                         # 复现已锁定的技能，补齐缺锁的声明
osdk skills remove web-design-guidelines
```

未传 `-a` 且没有 `[skills].default_agents` 时，`add` 会检测已安装 Agent：只检测到一个时自动
选择它及所有共用 `.agents/skills` 的 Agent，检测到多个或一个也没检测到时进入 Agent 多选。
`--yes` 接受检测结果（未检测到时选择全部）；其他非交互调用必须传 `-a` 或配置默认 Agent。
只有多个实际目标目录时才询问链接或复制，单一目录直接复制。写盘前会列出所有目标目录并标明
将被覆盖的已有路径，未传 `--yes` 时统一确认。

在 `osdk.toml` 的 `[skills.<名>]` 中声明团队技能。执行 `osdk skills sync` 会安装当前平台
适用的缺锁声明，并将结果追加到 `osdk.lock`。用 `skills update` 更新已锁定的 GitHub ref 或
应用 Agent 列表变更。`sync` 和批量 `update` 会跳过 `when` 排除的技能。
点名更新被排除的技能会说明平台要求并退出 1。
在 CI 或无终端时，如果需要选择 Agent，请配置 `agents` 或 `[skills].default_agents`，
也可传 `--yes` 接受推荐目标。
`sync` 替换已有但未锁定的技能目录前需要确认。在 CI 或没有终端时，可传 `--yes` 确认替换，或先移走旧目录。
要在更新时仍固定到同一 GitHub commit，配置 `ref = "rev:<commit>"`。
要更换固定 commit，修改 `ref` 后联网运行 `skills update`。
设置 `[skills].scope = "global"` 默认使用用户级 Agent 目录，也可为单次命令传 `-g`。

如果 `skills list` 或 `skills remove` 报告上级锁候选条目，见
[子项目恢复指南](site/guide/ai/skills.md#恢复旧版子项目的技能)。

指南：[Agent skills](site/guide/ai/skills.md)

## 场景：控制下载源、离线与安全策略

让 osdk 排序可用下载源、固定首选镜像、添加可信内网源，或用 `--source ID` 为本次命令指定首选源。
给工具的下载源排序时，如果候选源里没有这个 ID，osdk 会提示并继续按原有策略排序。
Cargo、Conda、项目内隔离安装的 npm 工具，以及显式 pin 或 `--source` 的 Go 工具，在复用同版本前会核对来源。换源会从选定源安装，失败保留旧安装。

```bash
osdk source list node
osdk source test node
osdk source pin node tuna
osdk source add node --id mycorp \
  --download-url https://mirror.corp/node/ \
  --index-url https://mirror.corp/node/index.json
osdk --source official install go@1.22
```

模型仓库的 metadata 与 CDN 冷启动比 SDK 索引更重，因此使用独立探测预算：默认
`sources.model_probe_timeout_ms = 8000`，分别应用于 metadata 解析、响应头和 64 KiB
样本读取。osdk 优先探测仓库中最小的非空文件；只要成功拿到响应，就认定来源可达，
即使样本 body 超时也只记为吞吐未知，不再误报 `unreachable`。全部来源均失败的结果
不会按常规 6 小时 TTL 缓存。

由 osdk 自身执行的下载并非失败即停。普通归档保持最多 3 次（等待 400 ms、800 ms）；
模型文件默认尝试 6 次，按 1/2/4/8/8 秒指数退避，并输出可见的重试警告。可通过
`osdk config set` 调整 `sources.model_download_attempts` 和
`sources.model_download_retry_base_ms`；`sources.model_read_timeout_ms`（默认 60000）会让中途
断流的请求超时失败并转入重试，而不是永久挂起。两类下载都保留 `.partial` 文件及 ETag /
Last-Modified，通过 `Range` + `If-Range` 断点续传；服务端忽略或返回错误 Range、对象
变化、来源 URL 改变时会安全重头下载。探测成功或 HTTP 200 并不代表工具源已经可用：
归档、裸二进制和自升级产物只有在 checksum/attestation 校验通过、归档能解包且必需文件
存在后才会被选中；任一步失败都会继续下一个排序来源，receipt 记录真正通过验证的来源。
模型在某个来源耗尽尝试后同样会继续下一个排序来源；所有来源都耗尽后才终止。

pip 或 uv 已配置单一索引时，`pypi:` 用它查版本和安装。全局工具忽略项目 uv 配置；uv 追加索引保留默认 PyPI，并要求 uv 保持 first-index 选择语义。没有配置原生索引时，可以通过 `[registries.python].urls` 指定 osdk 可用的镜像。设置 `[settings.precedence] python = "osdk"` 后，查询和安装统一使用选中的 osdk 索引，忽略原生追加索引。`go:` 安装和受管 `go` 命令会保留 Go 原生模块代理与私有模块设置，包括用 `go env -w` 保存的值和激活后为单条命令指定的 `GOPROXY`。查私有工具版本时，只在 Go 的免代理范围内尝试父模块路径。Go 锁保留模块与精确版本，团队成员和 CI 可使用不同的本机代理设置回放。

环境变量里已经设置的镜像（`RUSTUP_DIST_SERVER`、`GOPROXY`、`npm_config_registry`
等）会先经过校验，再与 osdk 内置镜像一起参与测速竞争，因此过期或不可用的值不会
仅因为存在就胜出；不可用时会给出提示而不是被静默忽略。如果需要无条件遵循它，
或希望它缺失时直接报错：

```bash
osdk --source-mode env install rust@1.98.0
```

Go 的模块代理是一条独立通道：`[sources.go]` 只决定从哪里下载 Go 工具链本身，
而 `go build` / `go test` 拉取依赖走的是 `GOPROXY`。运行受管 go 时 osdk 会
自动写入一份按优先级排好、以 `|` 连接的 `GOPROXY`（官方源在前、镜像随后、
`direct` 兜底），因此 `proxy.golang.org` 不可达时会自动改用镜像而不是直接
失败。用 `|` 而不是 `,` 是必须的：逗号只在 404/410 时继续尝试下一个，连接
超时会被当成终止错误。

这组镜像用 `go-modules` 这个名字单独管理，与工具链归档源 `[sources.go]` 互不影响，
常规的 `osdk source` 子命令都适用：

```bash
osdk source list go-modules
osdk source test go-modules
osdk source add go-modules --id corp --download-url https://goproxy.corp/
osdk source pin go-modules goproxy.cn
osdk source unpin go-modules
```

pin 表示「优先尝试」而不是「只用这一个」：被 pin 的源移到首位，其余仍留作回退，
因此单点不可达不会直接导致构建失败。只想保留一个端点时，在配置里用
`[sources.go-modules].disable` 去掉其他源。

自己设过 `GOPROXY`（包括 `off`、`direct` 这类策略值）时，osdk 不会覆盖它。

成功联网下载后，可以用 `--offline` 强制只使用缓存。安全要求更严格时，可收紧
产物校验策略：

```bash
osdk --offline install node@20
osdk --require-checksums install github:sharkdp/fd
osdk --attestations required install github:cli/cli@latest
```

离线安装 SDK 时，如果归档缺失或解压失败，报错会列出文件名。处理方法见[离线模式](site/guide/sources/offline.md)。

每个命令只按它实际能做的事请求审阅：`install`/`use`/`upgrade` 看校验设置与
下载来源，`osdk run` 看 `[task]`，`pkg apply` 只看在本机适用的
`[sys.pkg]` 条目——model 配置在任何情况下都不要求信任。仅声明安装哪些工具或包
不在此列；被拒绝时，osdk 会逐条列出具体是哪些键以及各自原因：

```bash
osdk --yes trust ./osdk.toml     # 这份批准对 osdk 和工具 shim 都生效
osdk trust list
osdk untrust ./osdk.toml
osdk trust prune                 # 清理配置文件已不存在的记录
```

`[tasks]`、`[models]`、`[skills]` 等条目集合保留复数；单例设置和命名空间使用
`[task]`、`[container]`、`[alias.tools]`、`[sys.pkg]`。旧版 `[task_config]`、
`[containers]`、`[aliases]`、`[syspkg]` 与临时的 `[sys.pkg.packages]` 仍可读取；先运行
`osdk config migrate --dry-run` 预览，再用 `osdk config migrate` 改写。

指南：[下载源与镜像](site/guide/sources/mirrors.md) ·
[离线与预发布](site/guide/sources/offline.md) ·
[完整性与 Attestation](site/guide/sources/integrity.md) ·
[项目配置信任](site/guide/config/trust.md)

## 场景：检查并操作原生容器运行时

Docker Hub 开箱内置两个由运营方公开说明的 pull-through cache：`mirror.gcr.io` 和
`docker.m.daocloud.io`。osdk 会用 `library/alpine:latest` 匿名测速，校验 Manifest 等价性与
有界分层样本，再按实测延迟推荐通过检查的镜像。已信任的用户或项目配置中的显式 policy
会完整覆盖这些内置候选：

```toml
[container.registries."docker.io"]
mirrors = ["https://mirror.example/"]
anonymous_only = true
resolve = "mirror"
```

```bash
osdk container doctor
osdk container doctor --runtime docker --builder my-builder
osdk container doctor --json --check
osdk container registry test docker.io
osdk container registry test docker.io \
  --image ubuntu:24.04 --platform linux/amd64 --json --check
osdk container mirrors plan docker.io --runtime docker
osdk container mirrors plan docker.io --runtime docker \
  --native-config /etc/docker/daemon.json --json
osdk container mirrors apply docker.io --runtime docker \
  --native-config /etc/docker/daemon.json
# 自动化采用两步流程，并绑定本次生成的精确计划：
plan_id=$(osdk container mirrors apply docker.io --runtime docker \
  --native-config /etc/docker/daemon.json --dry-run --json | jq -r .plan_id)
osdk --yes container mirrors apply docker.io --runtime docker \
  --native-config /etc/docker/daemon.json --accept-plan "$plan_id" --json
osdk container cache status --json --check
osdk container cache status --runtime buildkit --builder my-builder
osdk container pull ubuntu:24.04
osdk container pull ghcr.io/example/tool:1.0 \
  --runtime containerd --platform linux/amd64 \
  --address unix:///run/containerd/containerd.sock --namespace default
osdk container prune --runtime docker --scope images
osdk container prune --runtime buildkit --scope build-cache --builder my-builder
osdk container prune --runtime docker --scope images --json
```

`container doctor` 会先报告选中的 runtime，再展示同一次探测已获得的类型化事实：Docker
版本/平台/rootless/Desktop 与 mirror origin；containerd 版本和 Registry 配置状态；以及
Buildx driver、节点状态、BuildKit 版本、endpoint 与平台。其 schema version 2 JSON 不包含
context、builder、节点名称、namespace、原生配置路径及可能带敏感信息的 endpoint path/query。

Docker 拒绝当前用户访问时，人类可读输出会优先提示 Linux rootless Docker，并给出
rootful 主机的 `docker` 组处理方式和“该组近似 root 权限”的警告。已有 rootless daemon 的用户
通常只需切换到它创建的 context，再以普通用户运行 osdk：

```bash
docker context use rootless
osdk container doctor --runtime docker
```

不要通过放宽 socket 权限或日常使用 `sudo osdk` 来规避诊断；详细安装、用户级
`daemon.json` 路径和重启步骤见容器指南。

Registry 测试只使用匿名 HTTPS，可检查 image digest、平台选择与有界 Range，并对通过
内容校验的 mirror 排序。Registry 测试和 mirror 测速中，`linux/arm64` 和 `linux/arm64/v8`
都选择默认 ARM64 变体，`linux/arm` 和 `linux/arm/v7` 都选择默认 ARM 变体。
固定 digest 的镜像即使 upstream 不可达也能验证 mirror；可变 tag
仍必须由 upstream 解析。每份 mirror plan 只针对一个已配置 policy（Docker Hub 也可使用
内置 policy）和一个显式 Docker、containerd 或 BuildKit 控制面，并报告确定的 `plan_id`；
本来可执行的本地 plan 如果没有
显式原生配置路径，会标为 `manual-only`。规划不会写原生配置、启动 builder 或重启 daemon。
Plan JSON 可能包含操作所需的绝对路径、builder 名、mirror origin 及是否存在 path prefix，
但不显示精确 mirror prefix、现有配置内容或生成的 candidate bytes。`mirrors apply` 在一次
调用内完成测速与规划，交互确认时不要求复制 ID；确认后会在锁内复核输入，使用 `dockerd --validate` 校验生成的 daemon JSON，
再原子替换文件。它不会自动提权，也不会重启 daemon 或重建 builder。无人值守 `--yes` 必须带本次计划对应的
`--accept-plan`；先用 `--dry-run --json` 获取 ID。JSON 预览失败时仍会先输出完整 Registry 诊断，再以非零状态退出。

`container pull` 默认使用生效的 runtime 与 platform。`auto` 模式对 Docker 与 containerd
执行一次有界只读解析，再启动恰好一次原生前台拉取。显式选择 containerd 时必须成对提供
`--address` 与 `--namespace`；`auto` 仅在 containerd 胜出时要求二者，因此 Docker 无需它们
即可继续。在 Unix 上，osdk 接受规范的 `unix:///path/to/containerd.sock` selector，并在
调用 `ctr` 时渲染成它要求的原生 `/path/to/containerd.sock` 参数。子进程继承 stdio，osdk
等待它结束并返回直接退出码；Unix 上若由信号终止，则
规范化为 `128 + signal`。启动后不会回退到其他 runtime，也不会把镜像复制到 osdk 存储。

`container prune` 默认只输出预览，可针对一个已发现的 Docker context 或 Buildx builder，
同时绑定 Docker endpoint 或 Buildx driver/node endpoint 拓扑的敏感信息安全指纹。只有不依赖
context TLS 材料、可通过本地 Unix socket 或 Windows named pipe 直接寻址的 Docker context
支持执行；它通过 `docker --host` 仅删除 dangling image。执行时必须同时
传入 `--execute` 与预览中原样返回的 `--accept-preview sha256:...`，然后确认执行提示（或使用
全局 `--yes`）。BuildKit 因可变 builder 名称无法原子固定而仅支持预览。虽然 `--scope` 仍是必填参数，但 containerd 没有任何可接受的 scope 组合：
不带 selector、也不请求执行时返回类型化“不支持”，传入 selector 或执行参数则会被拒绝。
该命令绝不会扩展为清理全部 system、container、volume、network 或实现私有存储。

指南：[容器运行时、Registry 与原生操作](site/guide/system/containers.md)

## 场景：查看宿主自带的包管理器

```bash
osdk pkg doctor
osdk pkg doctor --json
osdk pkg mirrors test
osdk pkg mirrors apply --dry-run
```

报告宿主上有哪些系统包管理器（目前是 winget）、版本、已配置的源及其信任级别。
`mirrors test` 实测各镜像源速度并排名，官方源一同参与比较。
只读：不安装、不改配置、不提权。`--json` 的输出带 schema 版本号，且与界面语言无关。

注意 winget 的镜像只加速搜索和列表，不加速安装包下载——manifest 里的下载地址指向
各软件厂商自己的服务器。osdk 会在输出里说明这一点。

`mirrors apply` 是其中唯一会改机器状态的命令：需要管理员，且必须带上
`--accept-plan` 指纹确认。装不上的镜像（比本机旧）会被提前拒绝，执行中失败会自动回滚。

指南：[系统包管理器](site/guide/system/packages.md)

## 场景：检查缓存并回收空间

```bash
# 把可信来源提供的摘要放进 SHA256，单独下载数据文件。
osdk cache fetch https://downloads.example.org/v1/image.img --sha256 "$SHA256" --output image.img
osdk cache dir
osdk cache env
osdk --yes cache clean
osdk cache prune
osdk prune --dry-run
osdk --yes prune
```

`cache clean` 清理下载归档和受管的 uv、pip 缓存。受管 uv 0.13.1 或更新版本
会等待使用同一缓存的安装结束。`osdk cache prune` 回收未使用的 uv 缓存，
`osdk prune` 回收未引用的共享内容。请在 pip 安装结束后再运行 `cache clean`。

先运行 `osdk prune --dry-run`，查看最多 20 个对象的哈希，以及所有候选对象的总数和逻辑大小。
文件仍有其他硬链接时，实际释放的磁盘空间可能更少。清理会等待本版 osdk 发布完对象。

下载副本默认最多保留 2 GiB；更大的模型仍可安装，成功后清掉超预算下载副本。运行 `osdk config set --global download_cache.max_size_bytes 0` 可成功即删。使用 `osdk cache status --json` 查看、`osdk cache trim --dry-run` 预览和 `osdk cache trim` 回收。本地内容和快照记录完整时，下载副本已删也可离线重建模型。

指南：[缓存与清理](site/guide/maintenance/cache.md)

## 场景：某个工具自己更新过，已与安装时不一致

```bash
osdk doctor --verify --tool node
osdk install --force node@20.11.1
```

`doctor --verify` 会核对安装清单中的工具名和版本，再重新哈希清单列出的文件。
工具自更新、手工改动或备份恢复不完整造成的差异都会列出来。
如果清单记录的下载回执有改动或已丢失，`osdk lock` 会停止写入，保留原锁文件。
在 Unix 上，两个 SDK 版本解压出的文件即使内容相同，安装时也能保留各自的权限。
使用符号链接安装时，请沿用原 store 的绝对路径，方便核对链接和文件内容。
普通 `install` 会跳过已有安装，可用 `--force` 重装受影响的版本。
重装 Node 这类归档工具时，如果缺少下载包或校验、解包失败，原安装仍可用。
只有开启 `--verify` 才会逐个读取文件，不影响普通诊断和工具启动。

动态工具按每个安装身份的实际目录校验。新安装的 PyPI 工具会记录完整性基线；旧安装需用 `--force` 重装后建立基线。Python 字节码缓存不参与校验。

指南：[诊断与安装校验](site/guide/maintenance/diagnostics.md)

## 场景：诊断环境或切换语言

```bash
osdk doctor
osdk doctor --verify
osdk current
osdk where node
osdk which node
osdk which node --json
osdk config path
osdk config list
osdk config get jobs
osdk config set shims.exclude "apkanalyzer"
osdk --lang en doctor
OSDK_LANG=zh osdk --help
osdk completions bash > osdk.bash
```

osdk 的命令、帮助、提示、错误和诊断支持中文与英文。`--lang` 覆盖单次命令的
语言，`OSDK_LANG` 设置当前会话偏好。

`osdk doctor` 还会报告代理状态。osdk 只从 `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` 读取代理，不读 Windows 的「系统代理」开关；两者不一致时它会明确指出并给出要设置的变量，而不是让「浏览器能上、osdk 超时」这种情况无从解释。

指南：[诊断](site/guide/maintenance/diagnostics.md) ·
[环境变量](site/guide/config/environment.md) ·
[Shell 激活与补全](site/guide/basics/shell.md)

## 支持范围

| 类别 | 当前支持 |
| --- | --- |
| 平台 | Windows、macOS、Linux |
| 运行时 | Node.js、Python、Java JDK/JRE、Go、Rust、Deno、Bun、Zig |
| 包管理器与 JVM 工具 | npm、pnpm、Yarn、Maven、Gradle、Kotlin |
| 其他开发工具 | 通过 `npm:<package>` 安装 npm 包、通过 `cargo:...` 安装 Registry crate 或 HTTPS Git 仓库、通过 `go:<module-or-command-path>` 安装 Go command package、通过 `conda:<package>` 安装 conda 包与 CUDA 等工具链、通过 `pypi:<project>` 安装 Python CLI（每个工具一个虚拟环境，依赖在环境间共享）、通过 `github:owner/repo` 安装公开 GitHub Release，或通过 `http:https://...{version}...` 安装精确 checksum 锁定的 HTTPS 制品 |
| Android SDK | NDK、platform-tools、build-tools、cmdline-tools、platforms、emulator 与系统镜像 |
| 模型平台 | Hugging Face、ModelScope、Civitai LoRA 版本 |
| Agent skills | 从 GitHub（`github:owner/repo` 含子目录）或本地路径安装 `SKILL.md` 包，链接进 Claude Code / Codex / Cursor / OpenCode / Gemini CLI / GitHub Copilot 等 Agent |
| 原生容器操作 | Docker Engine、containerd、Docker Buildx、匿名 OCI Registry 测试、内置 Docker Hub mirror 测速、安全原生 mirror apply、直接原生镜像拉取、原生缓存状态、本地 endpoint Docker 清理，以及 BuildKit 清理预览 |
| 项目输入 | `osdk.toml`、`.tool-versions`、常见生态版本文件 |
| Shell | Bash、zsh、fish、PowerShell |
| CLI 语言 | 中文、英文 |

## 文档

开始与配置：

- [使用指南目录](site/guide/index.md)
- [安装](site/guide/start/installation.md) · [快速上手](site/guide/start/quick-start.md)
- [配置文件](site/guide/config/files.md) · [环境变量](site/guide/config/environment.md) ·
  [命令行全局参数](site/guide/config/cli-options.md) ·
  [目录与存储](site/guide/config/storage.md) · [项目配置信任](site/guide/config/trust.md)

使用：

- 基本使用：[安装、切换与查询](site/guide/basics/commands.md) ·
  [Shell 激活与补全](site/guide/basics/shell.md) ·
  [控制哪些命令进 PATH](site/guide/basics/path-control.md)
- 项目：[项目工具链](site/guide/project/discovery.md) · [外置项目配置](site/guide/project/external-config.md) ·
  [锁文件](site/guide/project/lockfiles.md) ·
  [项目任务](site/guide/project/tasks.md) · [应用依赖](site/guide/project/deps.md) ·
  [GitHub Actions](site/guide/project/github-actions.md)
- 运行时：[总览](site/guide/runtimes/overview.md) · [Node.js](site/guide/runtimes/node.md) ·
  [Python](site/guide/runtimes/python.md) · [Java](site/guide/runtimes/java.md) ·
  [Go](site/guide/runtimes/go.md) · [Rust](site/guide/runtimes/rust.md) ·
  [Zig](site/guide/runtimes/zig.md) · [Android SDK](site/guide/runtimes/android.md)
- 工具：[包管理器](site/guide/tools/package-managers.md) · [npm](site/guide/tools/npm.md) ·
  [Cargo](site/guide/tools/cargo.md) · [Go](site/guide/tools/go.md) ·
  [Python](site/guide/tools/python.md) · [Conda](site/guide/tools/conda.md) ·
  [GitHub Release](site/guide/tools/github-releases.md) ·
  [HTTPS 制品](site/guide/tools/http-artifacts.md) ·
  [声明式 Backend](site/guide/tools/declarative-backends.md)
- 模型与 AI：[模型快照](site/guide/ai/models.md) · [Agent skills](site/guide/ai/skills.md)
- 下载源与安全：[下载源与镜像](site/guide/sources/mirrors.md) ·
  [离线与预发布](site/guide/sources/offline.md) · [完整性](site/guide/sources/integrity.md)
- 系统集成：[容器运行时](site/guide/system/containers.md) ·
  [系统包管理器](site/guide/system/packages.md)
- 维护：[缓存与清理](site/guide/maintenance/cache.md) ·
  [诊断与安装校验](site/guide/maintenance/diagnostics.md)

实现原理：[实现文档](site/internals/index.md)

欢迎通过 [issues](https://github.com/lejunyang/one-sdk/issues) 和 Pull Request
参与贡献。

## 许可证

MIT
