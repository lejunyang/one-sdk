# npm 开发工具实现

本页描述 `npm:<package>` 动态 backend 的内部边界。用户命令和配置示例见
[npm 开发工具](../guide/tools/npm)。它与固定 npm CLI 的 `npm` backend、项目依赖命令的
Registry 预检是三个相邻但不同的概念。

## 身份、解析与生命周期编排

[`ToolRequest::parse`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/version/mod.rs)
会先识别 `npm:`。普通包在包名后的 `@` 分隔版本；scoped 包先解析
`@scope/name`，再把其后的第二个 `@` 作为版本分隔符。请求解析与 inventory 身份都会
把包名规范为小写。空包名、只有 scope、多余路径层级、反斜杠、冒号或空白会被拒绝。裸 `npm`
继续映射内置 npm CLI backend，因此不会被动态 backend 遮蔽。

[`Registry::get`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/registry.rs)
按需构造 `NpmPackageBackend`。通用生命周期命令不需要为它添加专门的 Clap
子命令：`use`、`install`、`exec`、`outdated` 和 `upgrade` 都把同一个
`ToolRequest` 交给 backend；`list`、`current`、`where`、`uninstall` 与 `reshim`
则结合配置和磁盘 inventory 恢复动态 backend。

请求集合包含 npm 工具且没有 Node 时，
[`inject_node_dependency`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands.rs)
加入当前目录解析到的 Node，未声明时加入 `latest`。安装编排先串行完成 Node，再并发
调度其余工具。受管 npm 子进程只针对该受管 Node 运行；安装和 shim 执行都不
以系统 PATH 中的 Node 作为隐式依赖。

`use` 在该旧流程之前增加两条作用域分支：非全局 `npm:*` 请求会检查最近的
`package.json`，存在时直接修改该真实项目；全局请求忽略项目状态并安装到 osdk 自有
前缀。本地查找不到 `package.json` 时，则回到原有隔离 backend 路径。

解析或安装 osdk 自有的动态 npm 工具前，
[`identity_options`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/dynamic.rs)
只接受 `installer` 和 `allow_builds` 作为公开身份输入；lock 重放注入的内部
`__osdk_*` 字段会被刻意排除。installer 会规范化；`allow_builds` 将 false-like 值规范为
省略默认 deny 策略、true-like 值规范为 `true`，包列表则转为小写、排序、去重的逗号分隔
值；默认的 `installer=auto` 也会省略。未知公开 key 会在安装前失败。这些规范 material
options 与 tool、精确 version、platform、scope、dependencies 和 materials 一起构成完整的
规范安装身份，其带 domain separation 的 BLAKE3 `install_id` 使用 `b3-v2:` 格式。

## 安装器规划与单次委托

[`npm_tools.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/npm_tools.rs)
会在修改前完成整个安装器规划。`auto` 按固定顺序解析三个信号：声明的 `packageManager`、
拥有现有原生 lock 的安装器，最后是配置的默认值。目前支持 pnpm v9 与 npm lock v2/v3；
已知但不支持的格式则选择它的原生 owner。`packageManager` 声明会与 lock owner 交叉校验；
冲突或多个 lock 都会 fail closed。显式 `installer=npm|pnpm` 可覆盖声明，但不能绕过 lock
兼容性。

兜底默认值来自 `settings.npm.default-installer`（`OSDK_NPM_DEFAULT_INSTALLER`），它被建模为
独立枚举而不是复用规划器的 installer 类型，这样 `auto` 永远不可能被配置成自己的兜底，
将来新增 backend 也只需改动一处声明。由于该默认值只在两个项目信号之后才被参考，修改它
不会迁移任何已声明安装器或已拥有 lockfile 的项目。

首次发现会在不修改项目的前提下选择候选安装器。取得每项目 npm 锁后，osdk 会重新读取
manifest 与原生 lock，并用用户最初请求的安装器（`auto` 或显式选择）重新规划，避免并发
lock owner 变化留下过期的具体计划。锁内选出的具体计划随后固定用于调用。原生项目委托
使用精确的受管 npm 或 pnpm 可执行文件、受管 Node、预检后的 Registry 环境，并且只启动
一次子进程。非零退出会原样返回，不会改用另一原生管理器重放。依赖区段也在调用前固定：保留已有 production、
optional、peer 或 development 位置，缺失包默认作为开发依赖。所有项目 add 路径都禁用
lifecycle scripts。

## 真实项目发布与激活

项目安装器成功后，osdk 校验已安装包的名称与精确版本，解析其声明的 bin 条目，将每个
规范化目标限制在包目录内，并检查包管理器 launcher。原始 `node_modules/.bin` 不会加入
PATH；osdk 会改为构建不可变的筛选 generation，其中只包含项目配置所选 npm 包声明的
bin：

```text
<project>/.osdk/npm-bin/
  current
  publish.lock
  generations/<sha256>/
    manifest.json
    bin/<激活使用的筛选 launcher>

<project>/node_modules/<configured-package>/<declared target>
<project>/node_modules/.bin/<仅供校验、永不激活的源 launcher>
```

generation ID 是 schema、平台、排序后的选择与 bin 记录的 SHA-256。Unix 上的筛选条目
是指向规范声明目标的相对软链接；Windows 上则是调用受管 Node、经过约束的 `.cmd`
wrapper。所选包之间出现重复命令名时 fail closed（Windows 不区分大小写）。generation
先在 staging 目录构建再 rename；JSON `current` 指针通过临时文件原子替换。只有配置 spec
仍匹配的旧选择才会被带入新 generation。后续事务失败会恢复原指针；已完成但未被引用的
generation 可能保留，目前没有 stale-generation 垃圾回收。

发布后，osdk 原子更新 `osdk.toml` 中的精确 Node 与结构化 npm 选择，把紧凑的原生 lock
metadata 写入项目 `osdk.lock`，并信任刚生成的配置。这条分支不会创建 osdk 私有 npm
工具安装。`.osdk/npm-bin/` 是本地派生状态，通常应在 package 根使用
`/.osdk/npm-bin/`，或为嵌套 workspace package 使用 `**/.osdk/npm-bin/` 忽略，而不是
忽略将来 `.osdk` 下所有可能的文件。

每次 Shell 激活时，osdk 首先要求 npm 选择来自已信任项目配置，且配置与最近的普通
`package.json` 位于同一规范根。随后重新校验 `current` 指针、schema/平台与内容派生的
generation 身份、自有非软链接目录、精确文件集合、配置 spec、已安装包身份与版本、声明
目标及每个筛选 launcher。状态缺失或无效时会从激活增量中静默省略。有效筛选 bin 目录
会位于 osdk shim 与受管运行时之前；若其中包含 `node` 命令，则整个 generation 都会省略。

## 隔离与全局 npm 执行路径

隔离的 `install` 与 `exec` 通过
[`npm_package.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/npm_package.rs)
和
[`native_npm.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/backend/native_npm.rs)
以子进程方式运行受管 Node 自带的 `npm-cli.js`。该路径为每个 package/version 建立一个 osdk
私有合成项目；Node、版本选择和生命周期编排由 osdk 管理。

以子进程而非进程内链接解析器运行 npm 是一条有意划定的边界。`osdk` 是多线程 Tokio
runtime，任何会修改进程工作目录或环境变量的库都会破坏无关的 worker 线程，而子进程不会；
它同时也让卡死或崩溃的安装器不会拖垮整个 CLI。

子进程的环境不是继承而来，而是先清空再按最小白名单重建。`NPM_CONFIG_CACHE` 指向 osdk
自有 cache，`NPM_CONFIG_USERCONFIG` 与 `NPM_CONFIG_GLOBALCONFIG` 同时指向一份 osdk 自有的
空 `.npmrc`，因此环境中的用户级或全局 `npmrc` 无法改写 registry，也无法重新打开 lifecycle
scripts。Windows 上 osdk 直接用 `node` 加上解析出的 `npm-cli.js` 路径，而不是 `npm.cmd`，
从而完全避开 shell wrapper。代理变量按需转发；30 分钟超时与 4 MiB stdout/stderr 捕获上限
用来约束失控的安装过程。

全局 `use` 会在 osdk 控制的前缀中执行所选管理器真正的 global-add。npm 写出标准前缀布局，
osdk 随后对其做适配：

```text
<global-install>/lib/node_modules/<package>/    # Unix
<global-install>/node_modules/<package>/        # Windows

<cache>/npm/v1/cache/
<store>/npm/
```

osdk 在该树中定位选中的根包，清空原生 bin 目录，只根据选中包声明的 `bin` 重建可迁移
launcher。staging 根提升和 shim 发布之前，还会校验包身份、精确版本、目标路径边界、每个
launcher、inventory 与完成状态。

npm cache/store 会跨隔离、项目和全局操作共享，但每个项目或受控全局安装仍保留自己的原生
lock。`npm install --global` 不会写 lockfile，因此该作用域不会记录原生 lock 身份。确实需要
安装时，npm 与 pnpm 的全局委托会传递各自的原生 offline flag。

## Source 自动选择与缓存键

动态 npm backend 复用 npm CLI backend 的 artifact sources：默认候选为 npmmirror 和
npmjs 官方 Registry。它们经过通用 [`ranked_source_list`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs)：

1. 合成项目安装设置了 pin 时，仅使用选定源；
2. `ordered` 按 priority；
3. 默认 `auto` 并发探测，吞吐优先、TTFB 为次要因子；
4. 探测结果按 `cache_ttl` 复用，`--refresh-sources` 强制刷新。

未锁定安装在每个 source 前清空并重建 synthetic project。`osdk lock` 的 graph-only
解析同样逐源执行；每次先删掉上次的 `package-lock.json`，且命令固定带
`--package-lock-only --ignore-scripts`，因此失败产物不会冒充成功，也不会执行 package
lifecycle script。已有 lock 的 frozen replay 不换源、不重复运行。

source probe cache 使用 schema 2，并保存候选集合的 BLAKE3 指纹。指纹覆盖顺序、ID、
kind、index/download URL、priority、enabled、credential-forwarding 和 header 名；header
值只写摘要。因此改变候选不会沿用旧排名，凭据也不会明文写入 cache。离线模式可用
兼容的已缓存排序；没有兼容 cache 时保留静态顺序，但不会进行 probe。

osdk 自己发起的 npm metadata 请求和 source probe 会使用显式 `Source.headers`，但只发
给配置的 index/download origin；同源 redirect 保留 header，第一次跨源 redirect 后永久
移除。受管的 npm/pnpm 子进程只会收到 registry 覆盖以及一份 osdk 自有的空配置，因此真正
获取 package 时不转发 `Source.headers`。全局受管工具通过 `plan_isolated` 区分认证与路由：
`env_clear` 和空的 user/global npmrc 隔离的认证层不阻断匿名安装，但不复制任何凭据。
原生 registry 保留原 URL：已知公共源和私有/未知源都作为唯一候选（`Selected`，不探测、
不换镜像，不带凭据）；安装器以 401/403 拒绝私有源时，错误附上改用 `[registries.npm] default`
的提示。scope、URL 内凭据、自定义 TLS/代理、不可读配置和受管 Node npmrc 的认证仍拒绝。普通 `plan` 的原生透传行为不变。`package_registry.rs` 的 Registry
preflight 针对用户随后运行的
npm/pnpm/Yarn/Bun/Deno 命令，每次调用独立判断，不能与这里的 TTL cache 等同。

合成项目只解析原生默认 registry。仅 scope、代理、TLS 设置不改变工具源，仍沿用
原有 `[sources]`；真实默认源必须可匿名使用。离线跳过原生预检，`precedence.npm=osdk`
使用 `[registries.npm] default`。共享进程适配器标记注入的 registry；合成安装忽略匹配的
osdk 标记值和 npm 生命周期导出的 registry（Windows 上忽略 `npm_config_registry`
和 `NPM_CONFIG_REGISTRY` 两种拼写），然后重新读取用户原生配置。
版本查询、精确 integrity、锁图与安装子进程仍使用同一选定源。
默认全局配置路径与普通 npm 预检共用：显式 `GLOBALCONFIG` 优先，否则读取
`NPM_CONFIG_PREFIX`、`npm_config_prefix` 或 `PREFIX` 下的 `etc/npmrc`，只提取默认 registry。

## 构建脚本策略与结构化配置

对隔离和全局安装，默认 `BuildPolicy::Deny` 都会通过向受管 npm 子进程传入
`--ignore-scripts` 来禁用 root 与传递依赖的 lifecycle/build scripts。
`allow_builds` 从 CLI 字符串或结构化 `[tools]` 读取：

- false 值或空值仍为 deny；
- 包名数组会记录进安装身份，但当前 osdk 的 npm 安装适配器不支持包名列表；npm 12 的
  原生命令支持按包 `--allow-scripts`，受管安装尚未接入。因此在 npm 下该 allowlist 会在
  安装前直接报错，而不会静默放行整个依赖图。确实需要包级 allowlist 时请选择 pnpm；
- true 值是显式危险的全图放行。npm 12 起安装脚本默认被拦，此时会同时传入
  `--ignore-scripts=false` 与 `--dangerously-allow-all-scripts`，否则省略
  `--ignore-scripts` 并不等于放行；npm 12 以前脚本本就默认执行，只去掉
  `--ignore-scripts`，不发送旧版不认识的参数。无法读出受管 npm 的主版本时，
  `true` 在安装前报错，而不是发出一个无法兑现的放行承诺。

由于该 allowlist 仍是 material option 身份的一部分，修改它也会重新计算安装指纹；这样当该
包之后改用 pnpm 重新安装时，被记录的意图依然准确。

`osdk lock` 的 graph-only 阶段无论最终安装策略如何都设置 `ignore_scripts = true`、
`run_root_lifecycle = false` 和 `lockfile_only = true`。结构化工具项支持字符串、布尔值
与字符串数组；合并配置时，更高优先级文件的同名工具项整体替换较低层条目，不逐字段
继承。`use -o allow_builds=esbuild,sharp` 会规范化并持久化为字符串数组，true/false
则持久化为布尔值，使生成的项目配置继续保持结构化。

原生 pnpm 11 全局脚本诊断读取 `<PNPM_HOME>/global/v11/pnpm-workspace.yaml`，
`--global-dir` 指定的根则使用其 `v11/pnpm-workspace.yaml`。共享 core 解析器以 `allowBuilds`
的布尔规则判断当前包，匹配的拒绝规则先于允许规则；CLI `--allow-build` 覆盖同名键。
`ignoreScripts` 和 `dangerouslyAllowAllBuilds` 也按 CLI 覆盖全局 workspace 的规则处理。
本地压缩包按组内 `pnpm-lock.yaml` 的根依赖、版本与 tarball 路径匹配完整的
`包名@file:路径`。包名规则能拒绝本地构建，单凭包名无法放行。
调用项目及 XDG `config.yaml` 的 `allowBuilds` 不参与。超出可解析的规则或不可读文件报告
未知和路径，不据此推断历史执行。包定位按安装键和物理包目录去重，避免同一全局安装组
的实目录与 hash 链接重复诊断；不同版本和安装别名分别保留。pnpm 9/10 的版本分支保持各自的行为。

## lock schema 4、兼容 npm metadata 与原生依赖图所有权

`osdk.lock` 的当前写入格式是 lock schema 4，并保留 schema 3 的 npm metadata 模型。
每个 npm 工具记录 request、精确 version、
options 和 `npm` 元数据；当前不写通用 `artifact` 子表，也不把 graph payload 或路径写进
主 lock：

```toml
[platforms.linux-x64.tools."npm:prettier".npm]
package = "prettier"
installer = "npm"
scope = "project"
node_version = "24.1.0" # 可省略

[platforms.linux-x64.tools."npm:prettier".npm.native_lock]
kind = "npm"
format = "package-lock-v3"
sha256 = "<64 lowercase hex characters>"
```

公开的 `installer` 与 `allow_builds` 选项仍保存在 lock 的 `options` 表，并在读取时重新注入
请求；内部 `__osdk_*` metadata 不会写入该表。这与下文 `.osdk-install.json` schema 1 是两个
独立格式。本节所说的旧“schema 2 sidecar”专指 lock schema 2 的 npm graph sidecar，不是动态
安装身份格式。

写入时，CLI 会从已安装工具或声明的私有 option 中提取 npm 元数据：包名、installer、
scope、可选精确 Node 版本，以及可选 native lock 的 owner/format/SHA-256。项目感知的
`use` 对真实 `package.json` 旁的原生 lock 计算摘要。原生 lock 始终由所选包管理器操作
拥有。全局 pnpm 把原生 lock 保留在受控安装根内，并将其身份记录到用户 lock；
npm 的真实全局模式不会创建依赖 lock，因此没有该身份。原生 payload 本身不会进入
`osdk.lock`。主 lock 当前限制为 16 MiB，写入时只原子替换主 lock。

这是有意保留的限制：兼容的 npm metadata 不捕获传递依赖图，单靠它无法重建该图。真实
项目的原生 lock，或受控全局安装目录中的 pnpm 原生 lock，仍是依赖图事实来源。
npm 全局安装没有对应的 graph lock。

无参数 `osdk install` 读取 schema 3 或 4 lock 后，会把这些字段重新注入私有 option，并先校验
package/backend、一致的 installer/scope、可选的同平台 Node 精确版本，以及可选
native lock 的 format/SHA-256 是否满足 owner 的格式约束。主 lock 不再提供 graph/path，
因此这里恢复的是 metadata，而不是 sidecar 路径。

不含 npm 条目的 schema 1 lock 可正常读取，并在下一次成功写入时升级。含任意
`npm:*` 的 schema 1 lock（包括旧 inline graph）不能消费、merge 或保存；必须重新生成，
不能假装安全迁移成当前 metadata-only 格式。

旧 lock schema 2 sidecar 仍保持冻结读取兼容：读锁时如果遇到旧 sidecar 形式，osdk 会继续校验
`package`、Node 版本、`package-lock-v3`、64 位小写 SHA-256、规范 sidecar 路径，以及 sidecar
目录/文件非 symlink，再以 16 MiB 上限读取完整 UTF-8 字节并重算摘要。校验通过后，
graph 内容会作为兼容输入注入 backend。只有在后续成功写入主 lock 时，条目才迁移成
lock schema 4 metadata-only 形式；原有 sidecar 文件不会被自动删除。

安装清单只保存冻结依赖图的摘要。查询本地安装时，osdk 会读取安装目录里的 `package-lock.json`，
将 SHA-256 同时与安装回执和安装身份中的摘要比对。修改锁文件后即使同步改了回执，也无法通过校验。
重放原项目锁时，仍须完整校验上述 sidecar。

## 隔离/全局安装身份、shim 与冲突拒绝

隔离安装会扫描合成项目完整的 `node_modules/.bin`，因此记录的 bin 可能来自根包或传递
依赖。全局安装则会在规范化时重置包管理器生成的 bin 目录，只为选中根包声明的 bin 重建
launcher。两条路径都会写入 `.osdk-install.json` schema 1。其嵌套 `identity` 包含 `tool`、
精确 `version`、`platform`、`scope`、规范 `material_options`、`dependencies`、`materials` 与
`install_id`；`install_id` 是带 domain separation 的规范 `b3-v2:` 身份，也用于物理安装根。
相对可执行文件路径会针对该根校验；graph integrity、native-lock hash 等 backend-specific
观测值写入独立 receipt，且不会成为 alias ownership。bin 名必须是单一文件名，解析后的
canonical target 必须仍在根内；缺失 bin、重复名称、路径穿越或身份被篡改都会拒绝。扫描
不跟随符号链接，并对深度、数量和文件大小设限。

动态安装根位于 backend 与精确版本之下，并带身份指纹；隔离与全局 npm 仍属于不同
namespace。因此，同一作用域内相同的包和版本可以有多个安装身份。

普通 npm 卸载只从项目层读取选项，按点名的项目别名、项目包名直键、同包其他项目别名的顺序选择。
包名统一按小写比较。先合并命令行显式选项，再比较同一优先级的安装选项。
选中的别名有无效选项，或声明仍有冲突时，卸载会中止。

没有项目声明和显式选项时，按每份清单里的完整身份校验，包括 Node 依赖和 registry。
选定版本仍有多个身份时拒绝删除，全局选项不参与筛选。
只有全局安装通过校验、隔离安装均未通过或不存在时，才会提示全局安装未改动。
此时磁盘上仍可能有损坏的隔离副本。

`.osdk-tool.json` 只作为遗留状态识别 metadata。其旧 schema 1 与 schema 2 都不能授权复用、
activation、shim 执行、`where`、uninstall 或 `reshim`；这些动态 inventory schema 之间没有
兼容契约。遗留安装必须重新安装，发布 `.osdk-install.json` schema 1。

CLI 和 shim 根据精确安装身份记录建立 `bin name -> backend owner` 映射。对活跃动态请求，
复用、activation、shim 分发、`where`、uninstall 与 `reshim` 只选择完整 `b3-v2:` 身份与请求
匹配的指纹化根。身份缺失、过旧或不匹配都会 fail closed，不暴露 bin 路径，也不会选择同版本
的其他根。
当前 schema 4 lock bridge 中，精确受管 Node 依赖属于 install ID；只有作为安装前输入存在的
旧冻结 graph digest 才参与路径。紧凑 native-lock hash 在 lock 重放与全新安装后的注入形式相同，
因此它仍是需要校验的 receipt evidence，而不是路径选择器。未锁定安装后观察到的
graph/SRI 数据采用同样规则。

bin owner 判定是另一项独立
检查：

- 一个 owner 时直接路由；
- 运行时多个 owner 但当前配置只选中一个时，路由到该 owner；
- 运行时仍有多个候选时拒绝任选一个；CLI 生成/重建 shim 则始终按多个已安装
  backend owner fail closed，移除歧义的受管 shim 并报错；
- 同一 backend 的多个版本不是 owner 冲突，由当前目录的版本选择决定；
- Node 与独立 npm backend 对 `npm`/`npx` 的协作是唯一特例。

因此 fail closed 的边界是 **shim 发布与命令路由**。包内容可能已经成功物化到安装
目录；冲突不会把这一步描述成已回滚的全局安装事务。

## 全局安装脚本诊断

`GlobalDiagnosticContext::from_owner` 为托管与 System 入口统一初始化有效全局模式，优先级为 CLI、环境、用户、全局、builtin 配置，显式 `--no-global` 保留覆盖。来源采集和安装后诊断使用同一规则。`native` 只额外解析原生目录，托管入口仍使用共享 prefix。

包清单读取由 `backend::npm_package` 的 `InstalledNpmPackage` / `scan_node_modules` 统一负责：
共享记录包含安装键、manifest 名称与版本、link/alias 标记、安装脚本声明和已校验的 bin。
npm 迁移直接读取其 prefix 的 `node_modules`；pnpm 诊断的有界遍历只发现 `node_modules`，
随后使用同一读取器。`manifest_bin_entries` 允许没有 bin 的包，受控安装的
`package_bin_entries` 在它之上要求至少一个命令。迁移把单包解析错误升级为整体错误；
诊断把单包错误记入 `unknowns` 并继续检查其他包。精确版本和迁移原生包保护仍由迁移入口负责。

`osdk-core` 的 `global_scripts` 模块提供唯一的只读诊断。shim 在全局安装、更新或卸载退出后
调用它，`osdk doctor` 对存量包复用同一入口。它不新增 `Backend` trait 方法，也不引入安装
路径专属依赖；诊断代码本身会进入 shim，Linux release 实测 shim 由 5,145,080 增至
5,218,328 字节（+1.4%），CLI 由 17,842,216 增至 17,907,304 字节（+0.4%），都远低于
10% 的体积门槛。

输入是实际 manager 身份（版本从可执行文件自身的 `package.json` 读取；Unix 解析符号链接，
同时接受 `<node>/lib/node_modules/npm` 与 Windows 的 `<node>/node_modules/npm`）、调用
分类、完整子进程环境和全局布局。输出逐包区分三件事：声明的脚本类别（含 `binding.gyp` 的
隐式 node-gyp）、当前策略，以及 bin 目标观察（缺失、`ExeShellText`、不可读）。历史执行
记录固定为未知；声明脚本或目标存在都不单独证明安装成功。

管理器包根使用 `dunce::canonicalize` 简化 Windows 的 verbatim 路径。配置来源展示去掉
`\\?\` 前缀，UNC 路径仍显示为 `\\server\share`；文件访问保留原生路径语义。

npm 12 的策略按 CLI/环境、用户、全局、builtin 求值，全局安装跳过项目层；`ignore-scripts`
优先于 allowlist。allow 条目接受包名、`name@*`、精确版本，以及用 `||` 连接、每段都是精确
版本的写法；范围与 dist-tag 被忽略。列表只按逗号切分，与 npm 的解析一致。匹配对象是
npm 原生锁、已核实的 osdk 来源记录或链接记录的解析来源（registry tarball URL、`file:`/`directory:` 路径或链接
目标），不是包自报的 manifest 名：本地 tarball/目录要用记录的路径放行，别名按真实包名匹配，
解析来源缺失时结论降为未知，不拿自报名字冒充许可身份。放行提示同样使用记录的来源，
本地包给出 file 路径，别名给出真实包名；registry 重装目标取自解析 URL 的版本。
未知来源保留查证位置，并提示核实许可身份后在原安装命令上添加参数，不推导 registry 目标。pnpm 9 默认执行
构建，10/11 默认拒绝未批准的构建，并读取 `allow-build` 与 `only-built-dependencies`。
读不出的配置文件把结论降级为未知并列出路径。先读取 builtin 的默认配置路径，再按 CLI/环境、
用户配置的优先级选择 userconfig、globalconfig 和 prefix；全局安装跳过项目配置。
`${VAR}` 按完整子进程环境展开，支持 `${VAR?}` 缺省为空与反斜杠转义。无法确定的必需变量
按未知处理并列出所在配置文件，避免误用默认允许。

原生 npm 全局安装不保存 hidden lock。shim 在安装开始前读取明确指定的本地 tarball；安装完成后只读 npm cache 的对应 packument 和归档，核对 cache 的 SHA 校验与 registry integrity、归档 manifest 和实际安装 manifest。记录写在实际 prefix 的 `.osdk-script-sources.json`，只保存解析来源、管理器身份和文件绑定，不保存 argv、环境、脚本正文或认证信息。`doctor` 复用仍与当前安装文件绑定的已核实来源；文件变化后重新核实。

每次全局变更先使相关安装键的记录失效，并在内存中保留已有的来源与文件绑定。结束后优先记录新核实的来源；命令失败或没有取得新来源时，只有当前文件绑定与执行前完全一致才恢复旧记录。因此无变化的 update/rebuild 和失败重装保留原诊断，变化的安装仍按来源未知处理。非零退出不建立新来源。记录绑定 prefix、管理器路径和版本、安装键、完整 manifest，以及目录和 bin 的文件身份、时间与观察摘要。短锁只保护状态读写，不跨越 npm 子进程；重叠命令只允许拥有当前事务的操作更新记录。

采集支持明确的本地 tarball、精确 registry/alias 请求和带安装键的 remote tarball。目录链接继续读取实际链接目标。没有可核实 metadata、归档或请求身份时，返回未知并沿原安装命令查证，不生成 npm 锁文件，也不执行包代码。

`GlobalRequestedPolicy` 是受控构建策略的唯一模型。配置解析、原生安装参数和安装后诊断
使用同一类型；`receipt_identity` 写入 `deny`、`allow-all` 或 `packages:...`，
`from_receipt` 供 doctor 回读，旧版或未来回执中的未识别值保留为 Unknown。

osdk 自有全局安装的策略在安装时来自已校验的选项，在存量检查时来自 receipt 的
`build_policy`，不从用户 npmrc 重新推导：它的隔离
环境用空 user/global npmrc 加显式参数运行。修复建议因此是 `osdk use -g ... -o
allow_builds=...`，而不是原生 `npm config set`。link、alias 和本地 tarball 不会被编造成
registry 重装规格。

受控 `use/upgrade -g npm:` 在 `run_native_installer` 的真实执行边界捕获管理器身份、
argv、完整隔离环境与 npm/pnpm 布局，复用 `inspect_osdk_global_packages`。策略来自
已经校验的安装选项，因此尚未生成 receipt 的失败也能诊断。管理器失败或后续产物校验
失败时，在 `StagedInstall` 清理前输出提示，不写暂存身份的去重记录。正常安装等发布
完成后把诊断布局换成最终根，保留真实执行参数，再记录最终安装身份的观察。成功提示中的产物路径因此指向发布后的安装根。已有安装
复用不触发额外扫描；诊断不参与安装结果、发布回滚或清理判定。

System 与托管 shim 共用全局变更判定、扫描范围、检查和去重编排，各入口保留自己的未知项提示。
托管 shim 在子进程启动前只构造一次上下文，来源采集与退出后的诊断使用同一份 manager、调用和环境。

shim 在 `run_and_sync_global` 中保留子进程真实退出码，只对全局、非 dry-run 的
install/update/remove 触发检查。install/update 的显式目标收窄扫描范围，无明确目标时检查
完整布局；remove 即使指定包名也先读取完整布局，再清理该根下已经消失的键，保留仍存在
且观察未变化的其他包记录。
去重状态写在 `<data>/global/.script-diagnostics.toml`，键由 manager、全局根与安装身份组成，
只保存观察指纹（不含 argv、环境、token 或配置正文）。同一观察不重复提示，策略或产物变化
会重新提示，卸载后清理对应键；`npm --version` 这类非安装命令不做包扫描。诊断输出全部走
stderr，任何失败都只是提示。
状态和原因在显示边界按当前语言翻译，包括 receipt 中无法识别的 `build_policy`；
原始策略值、包名和路径保持原样，切换语言不改变持久化的观察指纹。

`doctor` 用当前可执行文件与当前环境重建上下文，并与 shim 共用同一条 package-manager 路由：
显式选中独立 npm/pnpm 或 `System` 执行来源时检查该副本，否则检查所选 Node 随附的 npm；
已安装但未选中的独立 manager 只作为候选单独标注，不冒充当前 manager。osdk 自有工具从安装清单和 receipt 读取；receipt 缺失或 manifest 不可读
时只把该包标为未知。某个 manager 或包失败不影响其余 doctor 输出。

## 主要验证点

相关单元与契约测试覆盖 namespaced/scoped parser、选项规范化、规范 `b3-v2:` 安装身份、
schema 1 身份校验、安装器规划、依赖区段保留、原生委托只执行一次、紧凑 lock metadata、
全局前缀参数、原生 lock 身份、筛选 generation 发布与重新校验、原始项目 bin 排除、
安装扫描和 shim 冲突行为。兼容性测试继续覆盖旧 lock schema 2 sidecar 校验、旧
`.osdk-tool.json` 只识别不执行，以及 lock schema 1 npm 迁移拒绝边界。跨平台行为仍需按仓库要求运行
Linux workspace 测试与完整 Windows GNU Wine 套件。

## 原生全局命令路由

直接原生全局安装与动态 npm receipt 分开。shim 扫描已知共享 bin 目录；npm/pnpm/Yarn 应用共用 Managed/System Node resolver，不解析或要求包管理器本身的安装。未选择宿主或所选宿主损坏时，在执行 launcher 前失败；已安装版本清单绝不充当默认选择。系统宿主通过完整子进程环境恢复注入的目录变量。所选宿主为受管 Node 时，`execution::node_child_path` 决定子进程 PATH：第一个 Node 目录之后列出的显式工具目录和共享 npm bin 排在完整 Node 目录之前，因此其中的普通命令优先于旧全局副本。遇到运行时命令重名时，osdk 在 PATH 更前面加一个缓存目录，只为发生重名的 `node`、`npm`、`npx` 或 `corepack` 放入所选 Node 已有的入口。原安装目录与共享命令仍可供子进程使用。Node shim、动态 npm 工具、npm/pnpm/Yarn shim（含系统包管理器搭配受管 Node）和 `osdk exec --tool` 共用这条规则；外部 Node 目录保持原顺序。可识别的原生可执行头跳过运行时选择，直接 env shebang 可选择 Bun/Deno。原生 wrapper 和绝对解释器保持不变，不转换成替代安装计划。

Yarn Classic 扫描 `node_modules/.bin`。Go/Cargo 输出目录也参与全局发现，其应用 shim 不解析编译器版本。Rust SDK 二进制及保留名称/文件身份确认的 rustup proxy 仍属于工具链。`reshim` 发现这些原生应用，不创建托管 receipt 或可移植 lock；原生包删除仍由原生管理器负责。

当 exec 执行计划已提供所需宿主时，直接解析已知原生全局入口，避免再次进入 shim 后用项目选择覆盖显式 CLI 版本。原生全局入口仍不属于 receipt/lock 的可复现安装合同。

全局命令对账同时比较已枚举的命令名称集合和聚合目录时间戳；仅时间戳
相同不能证明快速卸载重装或另一个 bin 目录没有变化。

## 托管 npm 的原生默认 prefix

Node 随附 npm（Unix 的 `lib/node_modules/npm`、Windows 的 `node_modules/npm`）
与独立 npm 根下的 `npmrc` 都记录 `Dirs::npm_global_prefix()`。使用 npm 的 builtin
配置层，避免 Windows 随附的 AppData prefix 先改变 globalconfig 查找位置。仅替换
该文件的 prefix 默认值，保留其他键；不改用户配置。原子替换断开 CAS hard link，
已有值相同则不写。安装、复用及 `reshim` 刷新默认值；不在 shim 启动或提示符热路径写盘。
迁移数据目录后应重新 `reshim`。环境注入继续覆盖 builtin；原始 npm 则保留用户配置、
环境、CLI 的原生优先级。

## 旧 Node 全局包迁移

`doctor` 只读各 Node 安装内 `node_modules`（Unix 为 `lib/node_modules`）的顶层包元数据，
含 scoped 包，不执行 npm。`node migrate-packages --to-global` 将共享 prefix 复制到同盘
临时目录，在那里安装精确版本（默认禁用脚本）；检查 package identity、bin 元数据、文件目标与 launcher
后才发布。不同版本须显式 `--package`。发布前失败删除临时目录，不改两份 live 安装；
发布后才以显式源 prefix 调用 npm uninstall。恢复失败会保留备份并报告路径。复制不复用
可变文件的硬链接。包目录名作为安装键，manifest 名称仅决定可否按 registry 包重装；
本地链接与别名包仍参与 bin 归属检查，但不会自动迁移。绝对链接或解析到 prefix 外的链接
不交给暂存 npm；npm 退出且迁移产物校验通过后，按原始链接文本恢复，再发布目录。恢复前
检查位置未被 npm 占用、父目录未被换成链接，冲突则中止发布。因此不会复制或写入外部项目，
相对链接在发布回原位置后仍指向原目标。

`--keep-shared --package NAME` 同时持有共享迁移锁和 osdk 全局 npm 状态锁。它检查包安装键、
真实目录、bin 目标和 launcher 归属。Unix 核对符号链接，Windows 核对批处理及已存在的 shell 包装器。
未选链接仍引用旧包时会停止。共享命令可通过 shim 路由后，先把归属旧包的入口再把包目录移入
源 prefix 内的同卷暂存目录。移动失败会逆序恢复，恢复遇到已占用的路径会保留暂存并报告位置。
进程中断时可从 `.npm-keep-shared-*` 按原相对路径恢复已移动的条目。共享 prefix 无写入，
清理和恢复都不调用 npm。直接运行 npm 的进程不受 osdk 锁约束。

Node 版本间迁移（`--to`）也显式指定 prefix，不受激活变量或 builtin 默认值影响。
执行前解析目标 prefix，在实际目录内备份全局 `node_modules` 和命令入口。Unix 上也按
`share/man/manN` 章节目录的实际指向备份手册入口。
回滚前检查受管 prefix 是否仍指向原目录。
备份保留原链接文本，Windows 上也保留 junction 和符号链接各自的类型。
打开 junction 备份目录时使用 Rust 的 Windows 长路径转换，覆盖备份路径超过 `MAX_PATH` 的情况。
安装失败后，Windows 先尝试离线卸载已落盘的计划内新增包。Unix 记录目标 npm 通过回调式
`fs.symlink`（包括 npm 8 使用的 `promisify(fs.symlink)`）或 `fs.promises.symlink` 成功写入的
手册链接，避免 npm 自行回退包目录后丢失依据。回滚将记录与快照对照，复核章节实际目录
及链接的设备、inode、状态变更时间和目标，只还原或移除能核实为本次 npm 写入的链接。
原有入口发生无法归因的变化时停止回滚。
随后按快照清理残留包和命令入口，无需 npm 重新枚举包或读取残缺的 manifest。
原有文件和链接只在发生变化时从备份还原，命令保留安装失败的错误。回滚失败时保留备份并报告路径。

`--allow-scripts` 要求共享迁移且显式 `--package`，将安装参数改为 `--ignore-scripts=false`，
覆盖继承的 ignore-scripts 配置，允许选中包及其依赖执行 npm 生命周期脚本。预览仍不调用 npm；
默认 skip 会明确保留源副本并提示该选项。报告分为预览与执行，版本冲突只在未选中时提示选择；
已选中则显示替换关系。目标路径只打印一次并单独换行，执行模式不打印预览提示；没有待迁移包
时也不提示 `--apply`。源目录的卸载始终使用 `--ignore-scripts`。
暂存目录提供发布前的文件回滚，不是脚本沙箱，无法撤销脚本写到 prefix 外的副作用。

Node `bin_names` 只接受 `node`/`corepack`，不再从目录位置推导第三方命令归属；缺省
占位仅保留 `node`，不虚构不存在的 Corepack。npm/npx 等仍由独立的路由集合补齐，
因此收紧 ownership 不会破坏 Node 随附包管理器的回退路由。

更新 builtin npmrc 时，只在文件当前哈希仍匹配已记录基线的前提下更新该条目的哈希；
新生成的配置可加入已有清单，但缺失或损坏的旧清单不会重建。不会重录整个安装目录。
因此合法 prefix 刷新不会触发 doctor 漂移，而已有 npmrc 修改或其他文件损坏不会被掩盖。

`reshim` 的 npm 默认值维护先于 execution target 与 owner 快照解析，单独枚举已有
Node/npm 安装；当前目录选择 system 目标不会跳过这些托管安装，也不会修改外部目标。

System 全局诊断复用托管入口的调用初始化，再解析独立的原生目录：选中的 manager、恢复的 child_env 和有效原生 prefix/global-dir 一起传入共享只读检查。原生目录解析复用脚本策略的配置层级；未知目录给查询位置，不回退到 osdk 共享目录。版本查询不执行新增包诊断，安装后提示保持原命令退出码。

Linux 上可用独立的 Node 和 npm 12 目录复测更新、重复安装、脚本策略和诊断去重。
加上 `--pnpm-root` 可对照 pnpm 11 的全局构建权限。测试使用本地压缩包，保留每次调用的退出码和产物。

```bash
osdk run npm-shim-global-mode --shim target/debug/osdk-shim \
  --node /path/to/node --npm-root /path/to/npm-12 \
  --pnpm-root /path/to/pnpm-11 --work-dir /path/to/new-state
```
