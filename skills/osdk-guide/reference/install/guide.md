# `osdk install`

安装一个或多个工具；不带操作数时按当前项目配置和 lock 复现。

```bash
osdk install [TOOL[@VERSION]...] [-o KEY=VALUE]... [--force] [--no-deps] [--include-lazy]
```

| 参数 | 语义 |
| --- | --- |
| `[TOOLS]...` | 可重复；为空时安装解析后的项目工具 |
| `-o, --opt KEY=VALUE` | backend 选项，可重复，对本次列出的所有工具生效 |
| `--force` | 已存在也重装；适合修复 `doctor --verify` 报告的漂移 |
| `--no-deps` | 仅裸 `install` 时跳过 `[deps]` 自动兑现；显式工具本就不跑 deps |
| `--include-lazy` | 裸安装也包含 `[tools]` 中 `lazy = true` 的条目；显式点名不需要此开关 |

```bash
osdk install node@20 python@3.12
osdk install rust@1.98.0 -o profile=minimal -o components=rustfmt,clippy
osdk install github:sharkdp/fd@10
osdk install                       # 按 osdk.toml / osdk.lock
osdk install --include-lazy        # 连同 lazy 工具一起安装
```

普通归档安装会登记下载回执。旧安装若未登记回执，普通复用不会补写，可用 `--force` 重装。
归档在选中目录的根层占用了安装程序的回执、清单或完成标记时，离线安装保留缓存并报错。
在线安装会尝试后续来源。若仍然失败，请换用没有冲突的归档。

从归档安装 Node 时，Windows 需要非空的 `node.exe`，Unix 需要非空且当前用户有权执行的 `bin/node`。
锁定归档和离线缓存也会检查。失败时先核对归档布局与权限。检查不会执行 Node，
复用已有安装时也不会重新检查。

安装或复用 Node/npm 时，会在托管 npm 自身写入共享 prefix 默认配置；直接执行
原始 npm、未激活 shell 时也默认使用 `data/global/npm`。升级后可用 `reshim`
补齐已有版本；这不会迁移旧包，也不改用户 `.npmrc`。

独立安装的 npm、pnpm 和 Yarn 会登记生成的启动脚本。复用旧安装时不会重写脚本或补登记，
可用 `osdk doctor --verify --tool npm` 等命令检查，确认需要修复后按原工具名和版本 `install --force`。

下载在单条带名称的进度行更新，并发下载各占一行；未知总大小时显示已下载字节，
续传从已有字节数继续。使用全局参数 `--quiet` 隐藏 osdk 进度。

对已有的固定归档安装，`--force` 会先准备新文件。下载、校验或解包失败会保留原安装。
后处理失败时尝试恢复原目录，恢复失败则报告备份位置。项目锁指定了不同的缓存文件名时，
在项目里运行 `osdk --offline install --force` 按锁重装，显式点名工具会绕过锁文件。

离线安装缺少制品时，按报错中的工具、版本和文件名核对缓存。只有 `.partial` 不能安装。
离线解压失败会保留归档。先检查磁盘空间和写入权限。如果摘要已经匹配，请核对上游归档。
缺失或损坏的文件可由安装器联网补取，无需清空缓存或跳过校验。
允许联网后，保留原来的项目、锁文件和安装选项，去掉 `--offline` 再装一次。
如果环境变量或配置也开启了离线模式，这次运行可设置 `OSDK_OFFLINE=false`。

相关配置：`[tools]` 见 `reference/configuration/tools.md`；自动应用依赖见
`reference/configuration/deps.md`；源与校验策略见 `reference/configuration/sources.md`
和 `reference/configuration/settings.md`。工具请求格式见
`reference/tool-requests/guide.md`。

`install` 安装开发工具；项目自身依赖使用 `osdk deps`。模型不会作为裸 `install` 的副作用
下载，使用 `osdk model sync`。

项目内的裸 `install` 优先复现当前平台 lock；当前平台整段缺失时，会从其他平台区段继承
与当前声明兼容且一致的精确工具版本，再为当前平台重新解析 artifact、checksum 与平台专属
元数据。若其他平台对同一工具锁出了多个兼容版本则明确报错；没有可继承版本时才按配置解析
最新匹配版本。配置回退只处理项目声明，不枚举用户全局配置中无关的固定版本，并在安装全部
成功后把精确结果写回当前平台 lock。项目外的裸 `install` 才应用全局配置，也不会在当前目录
凭空创建项目 lock。
显式 `install TOOL...` 是一次性共享安装，不修改 `[tools]` 或 lock；需要项目选择时使用
`use`。工具文件仍在用户级安装池中共享，因此项目请求的同一版本已存在时会直接复用并提示
已安装。

结构化工具条目的 `lazy = true` 只影响裸安装的默认批次；显式 operand 和被其他已纳入
工具需要的 runtime 依赖不会被跳过。已有 lock 缺少 lazy 条目时，`--include-lazy` 会从
当前配置补齐它们，同时保留 lock 中已有的精确请求。

`install --force` 会在持有安装锁时清除精确解析出的动态安装身份的完成标记，使 Go/Cargo 原生工具真正重建，而不是静默复用旧产物。

在线 `osdk install` 重放 Go 锁文件时，即使工具已经安装也会核对当前的原生源策略。修改代理或私有模块设置后需重新生成锁文件。离线可复用精确匹配的完整安装。

固定 `go:<module>` 的源后，同源、runtime 匹配的完整安装仍可直接复用；
`osdk --offline install go:<module>@latest` 无需 proxy metadata 缓存。
已有多个版本绑定不同 Go runtime 时，只在当前 runtime 兼容的候选中按版本号选择最高版本；
同样匹配时，1.10.0 优先于 1.9.0。
精确请求与锁回放仍只接受指定版本。
项目 lock 回放要求 proxy 和 module root 均匹配；只有其他来源或 module 的同版本安装时，
在线按锁安装，离线报缺少匹配安装。

`npm:<包名>` 的合成项目读取用户 npmrc 的 `registry`，匿名用于版本查询、锁图
与未锁定安装。用户凭据留在原配置里。没有原生 registry 时用工具的 `[sources]`。
原生源不能匿名访问时，可添加自定义源并通过 `--source <id>` 选择。

项目隔离的原生 npm 安装同样保留 NODE_EXTRA_CA_CERTS，并在切换到临时项目目录之前解析其文件路径；其他环境 npm 配置仍保持隔离。

## 已存在的环境变量告警

安装工具时，osdk 会检查该工具相关的环境变量是否已**持久**设置在用户/系统环境里（Windows 上读注册表 User/Machine 级，不看当前 shell 的临时 `Process` 变量；其他平台只看持久配置）。若已存在，会打印 warning，说明该变量会被 osdk 受管值覆盖，建议你清除它；或用 `[settings.<tool>] override_env = true`（顶层 `override_tools_env = true` 则对所有工具生效）显式让 osdk 忽略并覆盖这些已存在的可重定向变量。

`pypi:` 优先从 pip 或 uv 配置的单个原生索引查版本和安装。uv 会合并项目、用户、系统配置里的额外索引。合并后存在多个索引时，`pypi:` 会在查询或安装前报错。需要匿名可读的版本列表时，可先用 `osdk list-remote pypi:<project>` 检查。
