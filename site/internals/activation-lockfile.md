# 激活、Shim 与 Lockfile 实现

本页描述当前源码的实际行为。入口主要位于 [CLI 命令编排](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs)、[激活渲染器](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/activate/mod.rs)、[shim 生成器](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/shim/mod.rs)、[shim 进程](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-shim/src/main.rs) 和 [lockfile 模块](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/lockfile.rs)。

## 激活不是安装，也不修改当前父进程

`osdk activate <shell>` 只把一段 shell 代码打印到标准输出；调用方必须 `eval` 或 `source` 它。Bash 使用 `PROMPT_COMMAND`，Zsh 注册 `precmd_functions`，Fish 监听 `PWD` 与 `fish_prompt`，PowerShell 包装 `prompt` 函数。四者都是**提示符级**粒度：每渲染一次提示符最多执行一次 hook，而不是每敲一条命令执行多次。所有实现都会立即调用一次 hook，因此无需等待第一次目录切换。对应入口是 [`commands::activate`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs#L1847) 与 [`activation_script`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/activate/mod.rs#L48)。

PowerShell 的包装会保留你已有的 `prompt`：激活时捕获当前 `prompt`（没有则用内置默认），在自己的 hook 之后调用它；`osdk deactivate powershell` 再把它装回去。因此 Oh My Posh、Starship 或自定义 `prompt` 都不会被顶掉。早期版本改用 `PostCommandLookupAction`，它在**每次命令查找**时触发，一个十次迭代的循环会重跑整套激活 22 次，已改为现在的提示符级 hook。

每次 hook 调用都会执行 `osdk hook-env`。`compute_env_delta` 重新选择当前目录下已安装的
版本，收集真实 bin 目录和 backend 环境变量。CLI 再叠加共享缓存和已启用的模型 provider
变量。刷新时，shell 在当前 PATH 的原位置替换上一轮插入的段，恢复已结束作用域的变量，
再设置当前目录的变量。两次提示符之间加入的前缀（例如 venv）留在原位。

`OSDK_ADDED_PATH` 以所在 shell 的 PATH 格式保存插入段。`OSDK_ADDED_PATH_MATCH` 保存
`序号/总数`，两个数字从 1 开始。匹配时每次滑动一个条目，重叠的匹配也计数。匹配总数和
记录一致时，刷新替换对应的那一段，停用移除那一段。记录无效或无法定位该段时，保留
当前 PATH 中的条目。此时如需加入新段，刷新会把它前置并记录位置。

激活时 Zsh 的 `PATH` 或绑定的 `path` 数组已带唯一属性，插入段仍保有优先级。
激活把去重时移出的每一项及前后相邻的保留项写入 `OSDK_ZSH_PATH_MOVED`。
四种 shell 和原生读端在匹配到同一次激活段后，优先把这些条目放到原前邻之后，
前邻消失时放到原后邻之前。如果两边原本就没有保留项，则放回插入段的位置。
原有邻居都已移除时，条目放到 PATH 末尾。与插入段同名的条目总是放回；被去重折叠的普通目录
只在撤下插入段后仍有该目录时放回。在启动子 shell 后删掉最后一份也适用。
跳过的移动项不参与计算其他条目的位置。移动记录随所属插入段更新或清除。
`osdk exec` 和任务重建子进程 PATH 时，移交的是新插入段的记录。子进程据此
移除新段，已恢复到继承 PATH 的条目保持原位。任务的 `env` 显式设置 PATH 时，
shell、argv 和 Lua 共用这一设置，子进程不再携带外层或当前项目的 PATH 插入记录。

只有 Zsh 激活时实际移出的条目才有移动记录。手动删除原目录与 Zsh 后续去重可能产生
同样的 PATH，刷新、停用和原生读端都按插入段和已有移动记录清理。后续去重折叠的原有目录
可能无法恢复。详见 [Shell 激活的已知限制](../guide/basics/shell)。

原生读端 `ambient_path` 用同一规则为 dotenv/JSON 导出、不带 `--tool` 的 `exec` 和
任务计算继承 PATH，支持 Windows 原生盘符和 Git Bash 写法。各读端保留其余条目的顺序和
拼写。从 Git Bash 启动的 PowerShell 按同一规则识别继承的插入段记录，停用和刷新都会撤下它。
只有 `OSDK_ADDED_PATH` 的旧会话采用第一个完整匹配。仍带
`OSDK_ORIGINAL_PATH*` 的会话在 shell 中恢复一次快照后迁移，迁移前原生读端也使用该快照。
其他受管变量通过 `OSDK_ORIG_<KEY>*` 和 `OSDK_MANAGED_ENV` 恢复。任务在应用自己的
`env` 前恢复外层激活中当前项目已不用的变量，并从子进程环境中清除这些变量的管理记录，
避免嵌套调用再次恢复旧值。当前项目仍管理的变量保留原记录。

任务首次注入 `JAVA_HOME` 时，即使 shell 没有激活，也会为子进程保存原值和是否存在的标记。
后续任务沿用已有记录。任务或 Lua 的 `exec` 显式设置 `JAVA_HOME` 时，osdk 只为相应子进程
撤下 Java 的管理记录。任务和 Lua 的 `env` 表不能改写 `OSDK_MANAGED_ENV` 或
`OSDK_ORIG_JAVA_HOME` 及其 `_PRESENT`、`_SET` 标记。

## 解析顺序与 shim 优先级

活跃版本由共享 `resolve_active_config` / `resolve_selection` 路径选择。`settings.precedence.tool_order` 按来源类型排序，同类选最近声明；`tool_conflicts` 控制冲突检查。项目 `extends`、原生文件与全局配置的完整规则见[版本解析](./resolution#可配置的声明优先级)。显式版本与锁重放不参与重新排序。

普通 `osdk current` 应用锁定版本后，按托管运行时的本地版本列表检查安装状态。
匹配时展开别名，asdf 或 pyenv 有多个候选时按原写法显示首个匹配项。工具没有启动命令也可以算已安装。
动态包、`system`、未锁定的 LTS 选择器以及读不到本地列表时都不标缺失。
`--sources --json` 对托管版本始终返回 `executable: null`，已安装的也一样。

激活、shim、`osdk current` 和 `osdk where` 共用已安装版本匹配。Java 和 Python 按各自的发行版
或实现身份查找。Rust 按完整登记名查找自定义工具链，包括 `1.98.0-local.1` 这类
看起来像版本号的名字。数字版本回退只匹配发行版本。其他工具先用完整
选择器匹配，找不到时再尝试去掉发行版前缀。
Rust 的 `stable` 按渠道身份查找，接受 `stable` 和按隔离 rustup 的宿主设置限定的登记名。
Rust 运行和安装复用工具链目录校验。目标短名通过隔离 rustup 的 `which` 解析，
查询期间关闭自动安装。仅剩完成标记时，Cargo shim 会直接提示缺失，
再次运行 `osdk install` 会恢复实际工具链。安装复用前还会核对编译器和 rustup
记录的显式组件与目标，请求全部满足后才写入完成标记。
运行时把有效锁选出的 Android 包名作为精确身份匹配，版本别名只参与锁定前的声明解析。

项目选择和全局选择分别以配置为入口。`osdk use <tool>` 写最近的项目配置，找不到时在当前目录创建 `osdk.toml`，并 upsert 实际工具和注入 runtime 的当前平台 lock 条目；`osdk use --global <tool>` 写用户配置目录的 `config.toml`，不修改当前项目 lock。对项目感知的 `npm:<package>`，本地 `use` 还会在真实 Node 项目根更新 package manifest、原生 lock 和筛选 launcher；`use --global npm:<package>` 则更新 `$OSDK_CONFIG_DIR/osdk.lock`，全局 `go:<path>` 也维护用户 lock。[`config_edit`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/config_edit.rs) 通过唯一临时文件、sync 与 replace 发布单个配置。项目 `use` 在按项目 identity 的进程锁下快照配置和 `osdk.lock`，任一步失败都恢复两者；已完成的共享工具安装不回滚。全局 npm 变更另用专用 global-state lock 串行发布用户 lock、shim 和配置；全局 Go 工具的配置与 lock 仍是两次独立原子替换。

激活 PATH 是 shim-first，但只在至少存在一个已生成 shim 且存在活跃真实 bin 目录时加入 shim 目录。其后 package-manager 路径排在 Node 路径之前，再是其他运行时，参见 [`prioritize_managed_paths`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/activate/mod.rs#L300)。Unix shim 是指向 `osdk-shim` 的符号链接；Windows 同时生成 `.cmd` 包装器和供 Git Bash 使用的无扩展名入口。无扩展名入口优先用硬链接，跨卷等无法建硬链接时复制 `osdk-shim.exe`。保留共享 npm 版本的迁移会确认入口指向当前 shim，或与当前 shim 的字节一致。调用托管 `.cmd` 或 `.bat` 前，`osdk-shim` 会解析 Windows 短路径，使 `cmd.exe` 能执行完整路径超过传统 `MAX_PATH` 的安装，同时保持参数、标准流和退出码透传。安装完成后生成 shim，`reshim` 可重建；缺少 shim 二进制只警告，真实 bin 目录仍可通过 activation 使用。

shim 启动时重新加载配置并按当前工作目录选择已安装版本，不访问网络。托管执行会前置解析出的 backend bin，并保留兄弟命令的 shim。递归检查核对目标文件的分发器身份。JavaScript 包管理器还会加入受管 Node。npm、pnpm、Yarn、Bun 和 Deno 的依赖获取命令在真正执行前运行 registry preflight。Node 自带的 npm/npx 可被路由，但 Node backend 不取得独立 npm backend 的所有权，详见 [`routed_bin_names`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/shim/mod.rs#L25) 与 [`osdk-shim::real_main`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-shim/src/main.rs#L27)。

宿主回退的归属来自 backend 声明的命令、已安装版本发布的命令和包管理器路由。
各版 JDK 的标准工具（包括 `native2ascii`、`jaotc` 和 `jwebserver`）和
已知 rustup 代理仍可为残留 shim 提供归属。已安装版本只为实际提供的可选伴随命令发布 shim。
归属冲突且没有优先规则、动态包或可路由的原生全局包有同名归属时，shim 不进入回退。
重定向的 npm 目录不认领 `node`、`npm` 或 `npx` 的运行时 shim。对于 `corepack`、
pnpm、Yarn 和 Bun，shim 在已选 Node 可提供解释器且已选工具无对应启动器时，才使用
npm 全局启动器。选中的 Node 缺少可选的 Corepack 时，可以用该 Node 运行 npm 全局
Corepack。选中系统 Node 时也能运行共享 Corepack。共享包管理器复用托管工具的选源检查，
Yarn 主版本取自它自己的包清单。缺少 Node 选择时保留宿主回退，Node 选择无效或不可用时报错。
完成版本解析后，shim 从原 PATH 查找目标，跳过 osdk 目录和分发器，并恢复所属工具的
原生环境。普通命令直接执行，Node、npm 和 Go 保留原有校验。Windows 下的 npm/npx
通过 Node 直接运行 `node_modules/npm/bin` 下的 JavaScript 入口。
见 [shim 回退契约](../guide/config/tool-selection#unselected-shims)。

隔离与全局 `npm:<package>` 安装会把受控安装根中发现的命令和相对路径写入 inventory；
真实项目安装则校验请求包声明的 bin，并生成筛选后的
`.osdk/npm-bin/generations/<identity>/bin`；受信任项目激活只暴露该校验 generation，绝不
加入完整的 `node_modules/.bin`。shim
启动时扫描受管 inventory 以恢复 backend ownership，并为其 PATH 追加受管 Node。若多个
backend 导出同名 bin，运行时仅在当前配置能唯一选出 owner 时路由，否则拒绝任选一个；
CLI 生成对多个已安装 backend owner 移除歧义的受管 shim 并报错。`reshim` 在统一的
owner 快照上先排除所有冲突名，再生成其余 static、dynamic、system 和 native-global
入口；reconciliation 清理歧义入口，最后汇总所有冲突并以非零状态退出。诊断路径才
收集来源的版本及文件路径，不增加 shim 启动路径的扫描。
同一 backend 的多个版本由活跃版本选择处理，不构成 owner 冲突。详见
[npm 开发工具实现](./npm-tools)。

osdk 自有的动态 `npm:<package>`、`cargo:<crate-or-https-url>`、
`go:<module-or-command-path>` 与 `github:owner/repo` 安装使用 `.osdk-install.json` schema 1。
其嵌套 `identity` 记录 `tool`、`version`、`platform`、`scope`、`material_options`、
`dependencies`、`materials` 与规范 `b3-v2:` `install_id`。该指纹进入物理安装根，因此相同
backend/version 的多个身份可以共存。activation 加入路径或 shim 执行命令前，osdk 会派生
配置的精确身份，只选择对应根；复用、`where`、uninstall 与 `reshim` 使用相同选择。身份
缺失、过旧或不匹配都会 fail closed；`.osdk-tool.json` 只用于识别遗留状态，其 schema 1
和 schema 2 都不能授权执行。这与上面的 bin owner 歧义检查是两个独立条件。项目管理的 npm
activation 继续使用单独校验的 `.osdk/npm-bin` generation。Cargo 原生候选还会额外校验
receipt、metadata seal、binary digest，以及精确 Rust 版本/平台和有界构建关键身份；详见
[Cargo 开发工具实现](./cargo-tools)。
Go 原生候选在同一边界中校验精确受管 Go 版本/平台与有界构建关键 runtime 身份；详见
[Go 开发工具实现](./go-tools)。

## 信任边界

CLI 初始化在加载项目配置前按**命令作用域**检查信任，shim 则在同一要求全集上只筛自己走得到的键。作用域：安装类命令检查 `settings` 的校验开关、`sources`、`registries`、`tools.allow_builds`；`run` 检查 `[task]`；`pkg apply` 只检查在本机适用的 `[sys.pkg]` 条目；`container` 操作检查 `[container]`；`models` 不检查。信任身份是规范化文件路径加**受管键**规范化 TOML 内容的 BLAKE3，因此受管内容修改或仓库移动会使记录失效，改别的键不会；`OSDK_TRUSTED_CONFIG_PATHS` 可按规范化路径授权文件或目录。实现见 [`trust.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/trust.rs)。

CLI 与独立构建的 shim 计算批准摘要时，共用系统包配置解析和本机适用性判断。包管理器探测和安装代码只编入 CLI。

## `osdk.lock` 的读取语义

当前 writer 使用 schema 4。它为委托编译的工具增加可选的类型化 `native` 表，
记录受管 runtime id、精确 runtime 版本，以及 `version-only`、
`immutable-revision` 或 `floating-ref` 重放等级。Cargo Registry 条目还在 `native.source`
中记录规范、无凭据的 sparse HTTPS index；Cargo Git 条目不能携带该字段。Go 条目则在
`native.source` 中记录规范的所选 proxy，在 `native.module` 中记录发现的 module root；
两者都是如实进行 version-only 重放的必填字段。已有 schema 1 到 3
对非 native 工具仍可读取，并在下次成功写入时升级。由于旧 schema 无法表达 runtime
绑定，其中的 `cargo:` 或 Go module `go:` 条目会失败，并明确要求重新生成 schema 4
lock。Native metadata 只恢复为内部 request option，不会重复写入公开 `options` 表。
Cargo 与 Go 原生候选在复用或执行前还会重新校验 provider receipt、metadata seal、binary
digest 与精确受管 runtime 身份。

项目 lockfile 是项目根或其祖先目录中的 `osdk.lock`。[`find`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/lockfile.rs#L255) 从当前目录向祖先查找最近的现有文件。无参数且无 `-o` 的 `osdk install` 才尝试读取这条项目 lock 路径；显式工具或任何 `-o` 都绕过读取，改从配置/参数收集请求。裸安装会过滤当前 `[tools]` 中 `lazy = true` 的锁定或配置请求，`--include-lazy` 则保留它们。如果较早的默认安装生成了不含 lazy 条目的 lock，`--include-lazy` 会从当前 lazy 声明补齐请求，同时保留 lock 中已有的精确请求，再重写完整的当前平台结果。项目内从配置收集时会按 `tool_origins` 去掉仅由用户全局配置贡献的请求；项目外的裸 `install` 才保留全局请求。若项目安装因当前平台区段缺失或 `-o` 而从配置解析，整批成功后会用精确结果重建该平台工具表；显式工具则仍不写 lock。这个过滤不改变安装存储位置，项目与全局选择仍复用用户级安装池中的同一静态工具版本。另外，`use --global npm:<package>` 与 `use --global go:<path>` 维护用户配置目录中的 `osdk.lock`；该用户 lock 不参与上述祖先查找，也不是无参项目 `install` 的输入。

读取时完整解析 TOML，并接受已有 lock schema 1 到 3 以及当前 lock schema 4；其他版本会被拒绝。随后优先读取当前平台键。若文件存在但没有当前平台区段，无参数 `install` 与 `lock` 会从其他平台区段为当前配置中的每个工具寻找仍满足 selector 的精确版本：所有已锁平台一致时继承该版本，存在多个兼容版本时明确报错，没有兼容版本时才按当前配置正常解析。该过程只继承版本号；artifact URL、文件名、checksum、npm/native/pypi/conda 元数据都不会跨平台复制，而是在当前平台重新解析并写入新区段。已有当前平台区段仍作为完整快照直接回放。带通用 artifact 子表的非 npm 工具会被转换成保存版本字符串的请求，并注入 artifact URL、文件名、可选 checksum 与 subdir 等内部选项；npm 工具明确不能带通用 artifact receipt。lock schema 3 或 4 的 npm 工具恢复公开选项以及 package、installer、scope、可选精确 Node 版本和原生 lock 身份；主 lock 中没有 graph payload 或路径。lock schema 2 仍是兼容读取格式：其 npm 条目指向 `osdk.lock.d/npm/<sha256>.yaml`，sidecar 通过大小、symlink、UTF-8 与 SHA-256 校验后，完整 graph 才作为内部 option 注入。这个旧 lock schema 2 graph sidecar 与 `.osdk-install.json` schema 1 无关。含 npm 条目的 lock schema 1 不会被消费，必须重新生成。大多数 backend 的字符串是精确版本，但 Rust 浮动 channel 仍会由 rustup 在安装时解释。当前平台完整回放直接使用 `version`；当当前平台区段缺失时，其他平台的 `version` 只有在满足当前配置 selector 时才可作为继承候选，写入新区段时仍保留当前配置的原始 `request`。对带通用 artifact receipt 的 backend，全新或强制重装会在锁中存在 checksum 时校验它；若没有 digest/evidence 且 `require_checksums=false`，仍可能不做加密完整性校验。普通 CLI 会在进入 pipeline 前直接复用已带完成标记的安装，不重新校验 checksum；动态 npm/GitHub/Cargo/Go 复用还要求精确匹配 `.osdk-install.json` 身份。只有实际进入 pipeline 的调用才可能在其完成快路径重验请求的 attestation。锁中 evidence 是审计数据，不是验证输入。顶层模型记录由 `model sync` 写入，但当前无参数 `osdk install` 只消费平台工具记录，不会据此恢复模型。npm metadata、安装身份 schema 1 与旧 lock schema 2 sidecar 的兼容边界见 [npm 开发工具实现](./npm-tools)。

task 的 `tools` 依赖若在当前平台 lock 中存在匹配 backend，会复用其中的精确请求和内部
重放 metadata；没有 lock 条目时才回退到当前 `[tools]` 声明。runner 会先校验完整任务图
中的全部键，再以纯本地 inventory 检查就绪状态；只有确实缺失时才追加 install 信任作用域。
安装仍走普通批处理管线，因此 runtime 依赖、校验、identity 检查和 shim 生成没有第二套
task 专用实现。

平台键是 `os-arch`，Linux musl 额外带 `-musl`。`osdk lock` 对 Node 的 `arch` 选项使用目标架构键；普通 `upgrade` 使用当前 host 平台键。

## `osdk.lock` 的写入语义

写入目标由 [`project_lock_path`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs#L614) 决定：如果加载过项目配置，就固定写在该配置旁；否则复用向上找到的最近 lockfile；两者都没有时写当前目录的 `osdk.lock`。

[`merge_resolved`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/lockfile.rs#L771) 先读取整个现有文件，保留其他平台区段与顶层模型记录，但**清空并整体替换目标平台的 tools 表**。因此 `osdk lock node@20` 不是只合并一个 Node 条目：它会移除目标平台原先未包含在本次 resolved 集合里的工具。项目 `use` 改走 upsert，保留同平台其他工具，并同时记录自动注入的 Node、Rust、Go 或 uv runtime；项目感知 npm 还记录 installer/scope/原生 lock，Go 则记录精确 runtime 和 module/source identity。全局 npm 与 Go `use` 也在用户 lock 中 upsert。写出时统一使用 lock schema 4，其中公开选项会在后续读取时注入请求，并与动态 inventory 身份核对；已有的非 native schema 1 到 3 仍可读取，并在下次成功写入时升级。不会尝试迁移尚未发布的 schema-4 之前 `cargo:` 或 Go module `go:` 条目，它们必须重新生成。Native 重放 metadata 只通过内部 request option 恢复，不会重复写入公开 options 表。含 npm 条目的 schema 1 仍拒绝消费或写入。旧 schema 2 npm sidecar 在迁移前会回读校验；当前写入只原子替换主 lock，不生成新 sidecar，也不删除旧 sidecar。内部 `__osdk_*` options 不会写出；本地链接的 Rust toolchain 被拒绝，因为它不能形成可复现远程 artifact。模型 pull 则由 `merge_model` 只插入或替换同名 `[models]` 项，并保留平台表与其他模型，但同样不会迁移 schema 1 npm 条目。

保存过程先序列化完整文档，写同目录中包含 PID 和进程内序号的唯一临时文件，sync 文件后 replace `osdk.lock`，Unix 上还会 sync 父目录。一般项目 lock writer（如 `lock`、`upgrade`、配置回退的 `install`）周围仍**没有统一进程锁**：两个不同命令可以都读到旧状态，最后一次成功 replace 可能覆盖另一方的合并结果；读取也不持有共享锁。项目 `use` 是局部例外：普通工具与项目 npm 路径共用按项目 identity 的 `project-metadata` 锁，并在事务内快照/回滚配置和 lock。全局 npm `use` 使用 `global-npm-state.lock`；全局 Go 工具 `use` 尚未共用该多文件 journal/lock。

## 需要记住的边界

- “global” 指 osdk 控制的用户级选择；全局 npm 与 Go 工具 `use` 会写用户 `osdk.lock`，但不会改写当前项目 lock。npm 使用独立 global install scope；Go 工具在项目与全局选择间共用同一类身份指纹化原生安装根。
- 托管 activation 只选择已经安装的版本；找不到匹配版本时跳过该 backend，不会自动安装。
- lockfile 记录保存的解析结果与 backend 专属复现身份；项目 `use` 会串行并事务化自己的配置/lock 发布，但其他项目 writer 之间尚无统一锁。全局 npm `use` 的用户 lock 写入位于专用状态锁内。Rust 浮动 channel 不是不可变版本。重装会应用当前可用或策略要求的验证；已完成安装不会重做 checksum 校验。
- trust store 自身也采用临时文件加 rename，但没有 read-modify-write 锁、durability 或跨平台替换原子性保证；并发 trust/untrust 同样可能丢失更新。


主动启用 `system` 时，activation/shim 使用共享的外部执行目标，外部路径不进入托管 receipt 或锁条目。prefer 下 current/命令所有权发现不探测。托管激活仍只选择已安装版本且不安装；显式托管版本及锁重放不会悄悄换成主机程序。参见[系统工具](../guide/config/tool-selection#system-tools)。
