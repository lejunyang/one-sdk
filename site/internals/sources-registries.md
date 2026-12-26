# SDK Sources 与项目 Registry

osdk 有两套独立的网络选择机制，不能混为一谈：

| 机制 | 获取内容 | 配置 | 生效点 | 是否重跑消费者 |
| --- | --- | --- | --- | --- |
| SDK/tool source | Node、Go、Python、manager 二进制、`npm:<package>` 等 artifact 和版本 metadata | `[sources]`、`[sources.<tool>]`、`--source` | backend 解析及安装前 | 下载 URL 可 failover；不会重跑已启动的外部 manager |
| 项目依赖 registry | npm/pnpm/Yarn/Bun/Deno 执行项目命令时解析的 npm-compatible 包 | `[registries.npm]` 与 manager 原生配置 | `osdk exec` / shim 启动 manager 前 | eligible 调用在选中候选后最多尝试启动一次；全部候选不健康时不启动 |

`osdk install pnpm@11` 的 source 决定从哪里取得 pnpm 本身；之后 `pnpm install` 的 registry 决定项目依赖从哪里解析。`--source` 不会改写项目 registry。

## SDK source 排名

[`effective_sources`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs) 从 backend 默认 source 开始，移除 disabled 项，加入用户 custom source（同 id 覆盖内置项），过滤 `enabled=false`，最后按较小 `priority` 排序。

`effective_sources_with_env` 在此之上折叠环境变量提供的镜像：backend 通过
`Backend::env_mirror` 声明自己的原生变量（rustup 的 `RUSTUP_DIST_SERVER` /
`RUSTUP_UPDATE_ROOT`，go 的 `GOPROXY`），`Backend::validate_env_endpoint` 给出该
工具链自己的 endpoint 规则。取值按声明顺序取第一个非空项，先校验再入池，因此格式
错误会被报成配置问题而不是"镜像不可达"。校验通过的值以保留 id `env`、
`SourceKind::Custom`、`forward_credentials = false`、`priority = 1` 加入候选；与
既有候选 endpoint 相同时不重复加入，避免同一主机被探测两次。`mode = "env"` 时该
候选取代整个列表，缺失或不合法即报错。

先合并环境镜像，再处理 pin 与 `--source`。因此在 `auto` 模式下，匹配的显式选择优先，
而在 `env` 模式下，只有 `env` 能匹配。`env` 这个保留 id
不会出现在任何 per-tool `custom` 列表里，所以 Go 的私有 module 收窄逻辑
（`retain` 只保留 custom 与 pin 的 id）依然能把环境变量候选排除，私有 module path
不会因为设了 `GOPROXY` 而发往公开 proxy。`refresh` 探测的集合与选择时一致，否则
候选集合指纹不会匹配、缓存永远失效。实现见
[`source/env.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/env.rs)。

[`ranked_source_list`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs) 的算法是：

1. 显式 pin 或一次性 `--source` 匹配时移到首位，其余候选保留作回退。一次性覆盖按用户输入的工具名写入，须使用规范 backend ID。只有这次覆盖未匹配到后端筛选后的非空候选列表时才提示，解析和安装共用一次提示。
2. offline 时不探测；有候选集合指纹匹配的缓存时复用其排序，否则使用 priority 顺序；
3. `ordered` / `pinned` 策略也直接使用该顺序；
4. `auto` 优先读取按工具缓存的 probe 结果；全部缓存结果都在 TTL 内才算有效。cache schema 2 同时校验候选集合指纹，因此 URL、顺序、priority、enabled、凭据转发或 header 变化后不会沿用旧结果；header 值只保存 hash；
5. 缓存过期时并发探测所有 source，每个探测受 `probe_timeout_ms` 限制，最多读取约 1 MiB；
6. 成功结果按 `throughput - ttfb_ms` 的组合分数降序排列；失败项追加到尾部，仍保留为真实下载的最后 fallback。

版本 metadata 查询和 artifact URL 构造由各 backend 完成，所以不同 source 必须真正兼容对应 backend。共享 pipeline 随后按 URL 顺序执行完整候选尝试；每个 URL 内的瞬时失败最多重试三次，下载、checksum/attestation、解包或约定 subdir 任一步失败才切下一个 URL。probe 成功不是目标 artifact 可用性或完整性证明。Zig/Gradle 会合并排序 source 的 index 并重映射其中的绝对 artifact URL；Conda 会逐 source base 查询/求解，并按 repodata SHA-256 验证每个候选包 URL。实现见 [`source/select.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/source/select.rs) 与 [`pipeline/mod.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs)。

显式 `Source.headers` 用于 osdk 自己发起的 metadata 请求与 source probe，并独立于
`forward_credentials`。只有初始 URL 与配置的 index/download URL 同 origin 时才附加；
同源 redirect 继续携带，第一次跨源 redirect 后永久移除。header 值只以 hash 参与
metadata/probe cache identity，不明文写入 cache。受管的 npm/pnpm 子进程只会收到 registry
覆盖以及一份 osdk 自有的空配置，因此 `npm:<package>` 的 package fetch 不转发
`Source.headers`。项目操作可以使用原生可信配置；全局 npm 工具匿名安装，不导入用户凭据；仅有认证配置不阻断公共包，
私有/scope 等策略仍拒绝。详见 [npm 工具](/guide/tools/npm#source-与共享存储)。
Go command 工具有更严格的边界：存在 custom source 时只对这些 custom candidate（以及
显式 pin 的 candidate）排序，避免把私有 module path 发往公开默认 proxy。自定义 header
会被拒绝，因为 `go install` 无法执行 osdk 的逐请求转发策略。全新解析会把首选及其余
候选组成 `|` 分隔的 GOPROXY，让 Go 自己在一次 provider 运行中处理下载回退；lock 重放
在没有原生设置时恢复记录的首选 proxy，有原生设置时沿用本机策略，不比较指纹。配置原生源时，由 Go 处理查版本和下载安装。Cargo Registry 则在确定 source 身份前读取 sparse `config.json`
并探测精确 `.crate` URL，避免在 build script 可能启动后重跑。`pypi:` 优先使用原生配置中的单个索引做匿名查版本，并把它传给安装器。uv 全局工具只合并用户和系统配置，额外索引数组拼接、标量按优先级取值。
版本查询按 first-index 顺序，安装器接收相同 default/extra 集合；项目和 explicit 索引不参与。未配置原生源时才探测实际
project 页面，并把结果注入 uv/pip 的 default index。

## 已安装工具的明确选源

动态安装的快速复用先核对本次 pin 或 `--source` 的来源。Cargo 比较精确 sparse index。项目内的合成 npm 安装核对 registry，并将选定 registry 计入安装身份。全局 npm 安装用自己的 registry 预检规则，沿用原有安装身份。Conda 保存求解频道清单并按源基础地址核对。显式 pin 或 `--source` 的 Go 工具比较安装身份中的 `proxy` 与选定源。来源缺失或不同会进入正常解析与安装，同源可离线复用。新源失败保留旧安装，不清除其完成标记。

## 项目 registry 启动前预检

registry planner 在 [`package_registry.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/package_registry.rs)，调用点是 [`package_sources::apply`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/package_sources.rs)。它只处理明确 allow-list 中可能拉取 npm 包的命令，并先识别 manager family；Yarn major 无法可靠确定时保守透传。

直接 shim 的 manager 归属与 shim 生成共享同一组 Corepack 命令映射：`npm`/`npx`、
`pnpm`/`pnpx`、`yarn`/`yarnpkg`。独立 backend 有有效选择时优先；否则才回退到选中 Node
安装中实际存在的 Corepack launcher。Node 不把这些名字计入自身 ownership，因此
`reshim` 不会把刚为独立 manager 生成的 shim 当成冲突删除。Node/Corepack 下的 npm
和 pnpm 仍进入 registry planner；Yarn major 无法从 Node 版本推断，因此保守透传。

对没有原生源策略或显式 default、需要镜像预检的命令，每次调用都会执行新的、并发的匿名探测，不复用 SDK source probe cache。候选 endpoint 是 npm-compatible Registry 的标准 `<base>/-/ping`，必须满足：成功 HTTP 状态、非空 JSON object、响应不超过 64 KiB。每个请求有界超时；redirect chain 最多包含三个 URL（即最多跟随两次 redirect），且必须始终为原始 HTTPS origin，禁止降级、跨 origin、凭据 URL 与循环。探测不会携带 registry token、cookie 或从 manager 配置提取的 Authorization；普通系统 HTTP(S) proxy 环境仍由 HTTP client 使用。

候选选择规则：

- 显式 `[registries.npm].urls` 是完整候选集合，项目层整段覆盖用户层，并保持配置顺序，选择第一个健康项；
- 原生源声明（包括公共源）跳过自动镜像选择；显式 `default` 遵循 `settings.precedence.packages`，进程环境和 CLI 的源选择保持权威性；
- 只有纯内置集合按本次 latency 选择最快健康项；
- URL 会规范化并去重。

选中后只向该命令注入 manager 原生变量：npm `npm_config_registry`、pnpm 10/11 `npm_config_registry` + `pnpm_config_registry`、Yarn Classic `YARN_REGISTRY`、Yarn Berry `YARN_NPM_REGISTRY_SERVER`、Bun `BUN_CONFIG_REGISTRY`、Deno `NPM_CONFIG_REGISTRY`。

## 单次启动与 fail-closed 行为

对实际进入 registry preflight 的 eligible invocation，选中健康候选后 osdk 最多发起一次 manager 启动，且启动后绝不重试；所有候选不健康时不发起启动。进程创建本身仍可能失败。保守透传的调用不会进入这一 fail-closed 预检路径。

[`exec_cmd`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/src/commands/install.rs) 在 `package_sources::apply` 成功后只启动一次 manager。Unix 上先刷新 stdout 和 stderr，再用 `CommandExt::exec()` 替换当前进程。Windows 上用 `Command::status()` 启动并等待。直接 shim 路径也在 [`osdk-shim::real_main`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-shim/src/main.rs) 的唯一 `exec` 前执行同一 planner。`RegistryPlan::Unavailable` 在启动前转成错误；调用方直接得到 manager 的退出状态。Unix 的 `osdk exec` 集成测试覆盖：

- [`exec_registry_fallback_injects_only_the_manager_variable_and_runs_once`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs)：首选不可用、后备健康时，每类 manager 的调用 marker 只有一行；
- [`exec_registry_never_retries_a_failed_manager_command`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs)：manager 启动后退出 42，marker 仍只有一次；
- [`exec_registry_all_unavailable_starts_no_manager_process`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-cli/tests/isolated_cli.rs)：全部 probe 失败时 marker 不存在，并报告 command 未启动；
- planner 单测 [`all_failed_candidates_are_unavailable`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/package_registry.rs) 验证返回 `Unavailable`。shim 的单次启动性质来自上述控制流检查；这些集成测试没有覆盖直接 shim 或 Windows 路径。

## 保守透传与安全边界

自动镜像选择遇到以下情况不探测、不注入、不改写参数或配置，原样启动 manager：显式 registry CLI 参数；已设置对应 registry 环境变量；严格 offline 参数；命令不在网络 allow-list；显式 cwd/config 参数使配置上下文无法安全复现；原生配置不可读；存在 private/unknown registry、scoped registry、认证、TLS 或 manager-native proxy 设置；Yarn major 未知。原则是无法证明“匿名、公共、无 scope/auth”时不优化。

“registry 健康”只证明匿名 metadata endpoint 可用，不保证所有依赖都经过它。lockfile 或 metadata 中的绝对 tarball/Git URL、本地文件、workspace、git dependency、Deno JSR 或普通 URL import 都可能绕过默认 registry。osdk 不解析或重写 lockfile，也不代理凭据，因此固定到失效绝对 URL 的安装仍会失败；即使还有其他健康候选，也不会在 manager 已启动后重跑。完整设计边界见 [`docs/package-registry-design.md`](https://github.com/lejunyang/one-sdk/blob/main/docs/package-registry-design.md)。

显式统一配置通过 exec、shim、deps 共用的 adapter 生效。`osdk` 策略只改受支持的默认源/index 项，scope 路由、原生认证与插值留给 manager。无法确定原生配置最终命中文件时，诊断明确标为委托原生解析。详见[包源配置](/guide/project/deps#包源与原生配置优先级)。


工具来源排序、冲突处理、分生态覆盖及 uv 配置边界见[包管理器优先级](../guide/tools/package-managers#可配置的声明优先级)。explain 复用工具选择证据；freshness 输入文件不等于原生有效配置发现链。

PyPI 原生发现只由索引声明触发；没有索引时，凭据文件和 keyring 设置不参与源选择。

uv 源发现仅提取索引地址；运行模式由安装器处理。命名索引的 name= 前缀在地址解析边界去除。

全局 Python 工具的 Managed 安装分支覆盖继承的 PIP_EXTRA_INDEX_URL、UV_INDEX、UV_EXTRA_INDEX_URL；版本查询与安装使用同一受控默认索引，其他运行变量不清空。

安装器选择边界禁止将 uv first-index 多索引集合翻译为 pip extra-index；stdlib 仅接受单个默认索引，多个原生 uv 索引要求 uv。

uv 环境和配置文件索引以同一有序定义列表按名字合并。名字、URL与default/explicit保留至覆盖完成，被覆盖旧地址不会在扁平化时复活。
