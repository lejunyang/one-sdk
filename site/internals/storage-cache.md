# 存储、CAS、缓存与清理实现

osdk 把持久安装状态、内容寻址对象和可丢弃缓存分开。目录解析见 [`dirs.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/dirs.rs)，CAS 见 [`store/mod.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/store/mod.rs)，链接策略见 [`store/link.rs`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/store/link.rs)。

## 目录边界

默认布局如下。data 与 cache 根目录可覆盖，store 和 installs 另有专用覆盖变量；其余路径是从这些根派生的子目录：

- `<installs>/<tool>/<version>`：已物化的固定 backend SDK；`<installs>` 默认为 `<data>/installs`，也可由 `OSDK_INSTALL_DIR` 覆盖。
- `<installs>/<dynamic-tool>/<version>/b3-v2-<digest>`：osdk 自有隔离动态工具的指纹化安装根。
- `<installs>/npm-global/<package>/<version>/b3-v2-<digest>`：`use --global npm:<package>` 的指纹化安装根。包含 `.osdk-tool.json` 的旧版纯版本根只用于遗留识别，绝不会被复用或执行。
- `<data>/models/<name>/snapshots/<snapshot>`：已物化的模型快照。
- `<data>/model-refs/<root-id>.json`：各项目的精确模型快照引用。
- `<data>/store/<aa>/<bb>/<blake3>`：SDK 与模型文件共享的 CAS。
- `<data>/shims`：命令 shim。
- `<cache>/downloads`：下载的工具归档及其 checksum/source/attestation sidecar。
- `<cache>/tmp`：安装解压暂存区。
- `<cache>/remote`、`<cache>/sources`：远程 metadata 与源测速缓存。
- `<cache>/pkg`：下游包管理器与模型客户端的原生缓存。
- `<cache>/npm/v1/cache` 与 `<data>/store/npm`：npm 驱动的隔离、项目与全局 npm 工具共享的 cache/store；每个真实项目或受控安装根仍保留自己的原生 lock。

`Dirs::ensure` 在 CLI 初始化时先检查五个根路径，再创建缺少的目录。若某个根指向普通文件，检查就会停止，不会创建其他目录。创建阶段仍可能因权限等原因中途失败。

默认 store 与 installs 同在 data volume，便于 hardlink；`OSDK_STORE_DIR` 可把 store 移到其他卷，但这可能让物化回退到 reflink 或 copy。
每个动态根包含 `.osdk-install.json` schema 1；其嵌套 `identity` 包含 `tool`、`version`、
`platform`、`scope`、`material_options`、`dependencies`、`materials` 与规范 `b3-v2:`
`install_id`。复用、activation、shim 分发、`where`、uninstall 与 `reshim` 都由该身份驱动，
多个兄弟身份可以共存。`.osdk/npm-bin` 下的项目管理 npm 状态仍是独立的项目所有布局。
对 Cargo 开发工具，指纹还绑定精确受管 Rust 版本/平台、有界构建关键身份与 Registry/Git material。安装使用
sibling stage，其中包含私有 `home`、`cargo-home`、`target` 与 `tmp` 目录；这些 workspace
会在发布前删除，最终只保留已校验 `bin` 输出与原生 metadata。
对 Go 开发工具，指纹会绑定精确受管 Go runtime、所选 proxy/module root、tags 与白名单
构建环境。私有 home/GOPATH/temp 留在 sibling stage，而 module/build cache 分别共享在
`<cache>/pkg/go-mod` 与 `<cache>/pkg/go-build`。

## SDK 安装管线与锁

归档型 backend 进入 [`pipeline::run_with_attestation`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/pipeline/mod.rs#L129)，顺序是：

1. 固定 backend 获取 `installs/<tool>/.locks/<version>.lock` 的阻塞式独占进程锁；动态 backend 获取身份限定 lock，并持有到 backend-specific 收尾结束。
2. 在锁内检查 `.osdk-complete`。通常复用完整安装，必要时重新验证 attestation 并合并证据。固定工具用 `--force` 重装时保留旧目录，准备新归档，在版本锁内完成[替换或回滚](./installation)。
3. 删除同版本残留的不完整安装目录。
4. 复用或下载 `<cache>/downloads/...` 归档，验证 checksum/attestation。
5. 解压到 `<cache>/tmp/...-<pid>`。
6. 将普通文件写入 CAS，再物化安装树并写 `.osdk-manifest.json`。
7. 固定工具新建安装树后，先执行后端提供的收尾步骤，再写下载回执，最后写 `.osdk-complete`。

Node 的锁定归档和普通下载共用这一步。在设置 npm 或 Corepack 前，后端按宿主平台检查
命令路径、文件长度和执行条件。Unix 会核对当前用户对该路径的执行权限。
失败时丢弃本次安装树。检查不会运行程序，也不验证二进制格式。

锁覆盖下载、验证、解压、CAS 写入、物化和完成标记。固定 backend 串行化**相同 tool/version**；动态 backend 只串行化相同完整安装身份，因此兄弟身份可以独立执行。锁由 [`FileLock`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/lock.rs) 持有至函数返回并在 drop 时释放。委托给外部管理器的 backend 不一定经过这条共享归档管线，不能把该锁描述为所有 backend 的无条件保证。

`doctor --verify` 核对 `.osdk-manifest.json` 中的 `tool` 和 `version`。固定工具以
backend ID 和解码后的目录版本为准，也接受已登记的别名。动态工具逐个核对经目录校验的
`.osdk-install.json` 身份，避免把安装根的指纹当作版本。发现差异后，文件检查仍按实际
工具的规则执行。未登记的新增文件不计入变化。

`symlink` 模式下，普通文件仍在清单里记录原始哈希。`doctor` 用配置的 store 目录和
经过格式校验的 BLAKE3 摘要构造对象绝对路径，核对链接目标后独立打开对象，按句柄计算哈希。
store 根目录、两级分片和对象本身都不能是链接或 Windows 重解析点。没有可信 store 参数时，
文件校验仍会把普通文件变成链接报告为类型变化。

刷新托管 npm 的默认 prefix 时，osdk 按同样的规则核对 `npmrc` 链接和内容，再用普通文件
替换链接，只更新清单中的对应条目。Windows 上会先写好临时文件，再持锁移走原链接、
换入新文件。两次重命名之间，未持锁的读者可能短暂看不到文件。如果换入失败，osdk 会尝试
恢复链接。恢复也失败时保留备份。

安装进程被强制终止时，系统会释放版本锁，旧目录未必已恢复。若固定工具既有版本锁文件，
又登记了回执摘要，写锁前还要求 `.osdk-complete` 为普通文件，拒绝链接或无法确认类型的标记。
osdk 不会自动选择或恢复备份目录。

固定归档的可选字段 `artifact_receipt_hash` 保存 `.osdk-artifact.json` 原始字节的 BLAKE3 摘要。
回执由安装程序生成，不占用 CAS 对象。原地记录的安装可以通过 `files` 登记同一文件。
校验和写锁沿用各自的记录。没有记录时不会从当前回执补写摘要。
如果清单和回执同时被改写，本地比对无法证明下载来源。

写锁时，固定工具先以只读方式打开已有的版本锁，尝试获取共享锁，读完回执就释放。
安装进程持有独占锁时，写锁立即返回错误。若读取前版本锁不存在，读取后才出现，
这次结果也会丢弃。未安装的版本不会因此创建安装目录或版本锁。

## CAS 写入与物化

CAS 仍按文件内容的 BLAKE3 哈希寻址。在 Unix 上，`ingest_file` 优先移入解压好的文件，不覆盖同名对象。跨卷写入和 `ingest_preserve` 在目标分片目录中为每次写入单独创建临时文件。若其他发布者先写入，校验已有对象的哈希后才会复用。Windows 沿用原先的移动和复制方式。

`Cas::ingest_tree` 读取 SDK 解压文件或技能暂存文件的 Unix 权限。技能包只记录路径和内容，暂存时新建文件，不复制源文件的权限。

入库时文件权限与对象不同时，osdk 在安装目录中单独复制文件，通过打开的文件句柄设置权限，再移到目标位置。权限相同则沿用配置的链接方式。旧目标无法移除时停止安装，避免复制时通过旧链接改写其他文件。两种情况都不会通过符号链接或在共享文件上执行 chmod。

在 Unix 上，入库时发现已有对象损坏，会锁住损坏的文件，重新核对文件身份和内容，校验替换副本后再换入。为保留已有符号链接的访问方式，副本沿用原对象的普通权限位。若所有者或所属组会变化，或旧权限比新来源授予更多读写权限，则停止修复。指向已损坏文件的硬链接仍需重装对应版本。

模型使用 [`ModelStore::publish`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/model/mod.rs#L174)：先按 snapshot identity 获取 `models/<name>/.locks/<snapshot>.lock`，验证文件大小与可选 SHA-256，再用保留下载源的 `ingest_preserve` 写 CAS，物化到 PID 临时 snapshot，写 CAS manifest、模型 manifest 和完成标记，rename 到最终 snapshot，最后以临时文件加 rename 更新 `current.json`。模型锁只串行化相同模型 snapshot，不是模型级或全局 store 锁；同一模型的不同 snapshot 可并发发布并在 `current.json` 上 last-writer-wins，而 model removal 没有取得对应的模型级锁，也可能与发布竞争。这些 rename 没有 fsync/durability 或跨平台替换原子性保证。

[`materialize`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/store/link.rs#L132) 的 `auto` 顺序为：同文件系统先 hardlink，再 reflink，最后 copy；跨文件系统先尝试 reflink，再 copy。显式 hardlink/reflink 失败也降级为 copy。Symlink 只有显式选择才使用。manifest 记录每个普通文件的 CAS hash、模式以及符号链接目标，是 GC 的可达性来源。

## 不存在跨 manager 的包 CAS

CAS 去重的是 osdk 已验证并解压的 SDK 文件和模型文件。它**不解析、摄取或跨 npm/pnpm/Yarn/Bun/Deno/pip/Go/Cargo/Maven/Gradle 去重项目依赖包**。npm 驱动的 `npm:<package>` 操作共享 `<cache>/npm/v1/cache` 与 `<data>/store/npm`，pnpm 则使用自己的下游 cache/store；这些包内容都不进入 BLAKE3 SDK CAS。
Cargo 开发工具的 source 与构建数据同样只存在于 stage，不会提升为共享 Cargo cache 或
CAS；最终指纹化根只保留已发布 binary 与 osdk metadata。
Go module/build 数据使用上述 Go 自有 cache，同样不会进入 BLAKE3 SDK CAS；发布后的 Go
工具根只保留已校验 binary 与 osdk metadata。

[`cache_env`](https://github.com/lejunyang/one-sdk/blob/main/crates/osdk-core/src/cache/mod.rs#L23) 与 backend 的 `exec_env` 只是把各 manager 的原生缓存重定向到 `<cache>/pkg` 下的独立子目录，例如 npm、pnpm store、Yarn、Bun 和 Deno。变量只有在用户未设置时才注入；若值来自上一轮 osdk hook，则允许刷新。目录共用一个父根不代表内容协议统一，因此不存在跨 manager 的 package CAS 或跨 manager blob 去重。

## 下载策略与清理

见 [缓存与清理](../guide/maintenance/cache)。策略实现在 `cache/downloads.rs`：持久 index 仅登记实际消费的下载路径，记录 last-used 和成功提交状态。共享 lease 位于 `<cache>/download-policy-v1/active.lock`，不随下载清理删除；独占 trim 只 unlink 受边界检查保护的普通文件和固定 sidecar。整个 backend `install` 包括后处理被包装，模型 lease 则覆盖 resolve、并发下载和 publish。单文件模型下载锁仍保留以串行化相同文件。

新策略从不调用 CAS GC，不删除 store blob、安装树、原生 manager store 或 metadata。缓存根及下载树中的 symlink/reparse point、与持久目录重叠的配置被拒绝。多个本版本进程互相协调；旧版本和外部写入者不遵循新锁协议，不能声称它们也被保护。模型原文件通过 `ingest_preserve` 复制入 CAS；默认 snapshot 与 CAS 硬链接，因此通常有两个实体、三个路径。copy/跨卷会增加实体；reflink 与 hardlink 的占用不能按路径逻辑大小相加。

离线模型重建扫描规范快照路径中的两个 manifest，核对 identity、文件路径、hash、size，再验证 CAS 的 BLAKE3 和可用 SHA-256；源是 CAS，不登记为下载缓存。旧快照缺少文件时先拒绝额外/已修改数据，再构建完整 sibling stage；旧树保留在唯一 rollback 位置直到替换与 `current` 提交都成功，失败恢复旧树（若恢复本身失败则报告保留位置）。不会删除原安装中的唯一内容或 blob。只有实际记录的文件集可重放，卸载/GC 不会为离线重建永久保留孤儿内容。

`cache clean` 先校验下载、uv、pip 的目标路径，然后依次清理。下载阶段持有 osdk 自己的独占 lease。若 osdk 的安装正在使用该 lease，命令立即退出。

uv 0.8.19 起在安装时持有 `<cache>/pkg/uv/.lock` 的共享锁。原生 `cache clean` 到 0.13.1 才保留缓存根和锁文件，因此 osdk 从 0.13.1 起委托 clean。可执行文件缺失、无法启动，或版本在 0.8.19 至 0.13.0 之间时，osdk 尝试非阻塞独占同一文件，清理条目并保留目录和锁。已知低于 0.8.19 的版本会收到升级提示。 [0.8.18 初始化](https://github.com/astral-sh/uv/blob/0.8.18/crates/uv-cache/src/lib.rs#L314-L352) · [0.8.19 共享锁](https://github.com/astral-sh/uv/blob/0.8.19/crates/uv-cache/src/lib.rs#L397-L413) · [0.13.1 清理](https://github.com/astral-sh/uv/blob/0.13.1/crates/uv-cache/src/lib.rs#L544-L589)

`cache prune` 由受管 uv 0.8.19 或更新版本决定回收哪些条目。osdk 在自己的工作目录内将预检通过的 uv 缓存路径转成绝对路径，再通过 `--cache-dir` 和 `UV_CACHE_DIR` 传给 uv。两个委托命令都忽略 uv 配置文件和 `UV_NO_CACHE`。原生清理失败时会显示 uv 的诊断并退出。协调要求其他进程使用共享缓存锁且文件系统支持该锁。

`cache fetch` 按 SHA-256 登记下载副本。用户在缓存目录外保留一份独立文件，不生成安装记录或 CAS 对象。

### 下游缓存清理范围

| 对象与默认位置 | `cache clean` | `cache prune` | 原生命令与并发依据 |
| --- | --- | --- | --- |
| osdk 下载副本，`<cache>/downloads` | 独占下载 lease 后清理 | 保留 | osdk 安装/拉取持共享 lease |
| uv，`<cache>/pkg/uv` | 委托 uv，或持同一锁清内容 | 委托 uv | 锁协议与版本边界见上文 |
| pip，`<cache>/pkg/pip` | 提示风险后直接清理 | 保留 | pip 26.2.1 的 `cache purge` 逐文件删除，不会等待外部 pip 安装。 [pip 实现](https://github.com/pypa/pip/blob/26.2.1/src/pip/_internal/commands/cache.py#L165-L223) |
| npm，`<cache>/pkg/npm`、`<cache>/npm/v1/cache`、`<data>/store/npm` | 保留 | 保留 | npm 11.4.2 提供 `cache clean --force` 和 `cache verify`。文档描述缓存完整性，等待并发安装的行为未核验。 [npm 文档](https://docs.npmjs.com/cli/v11/commands/npm-cache) |
| pnpm store，`<cache>/pkg/pnpm-store` | 保留 | 保留 | pnpm 10.12.4 提供 `store prune`，与外部安装的并发行为未实测。 [pnpm 文档](https://pnpm.io/cli/store) |
| `PNPM_HOME`，受管执行用 `<data>/global/pnpm`，`cache env` 列出 `<cache>/pkg/pnpm` | 保留 | 保留 | 全局包和命令的安装目录 |
| Cargo，`<cache>/pkg/cargo`，Rust shim/exec 用 `<data>/cargo` | 保留 | 保留 | home 包含命令和配置。`cargo clean` 清理构建产物。 [Cargo 文档](https://doc.rust-lang.org/cargo/commands/cargo-clean.html) |
| Gradle，`<cache>/pkg/gradle` | 保留 | 保留 | Gradle User Home 含配置、wrapper 和运行状态。外部清理的并发行为未核验。 [Gradle 文档](https://docs.gradle.org/current/userguide/directory_layout.html) |
| Go，`<cache>/pkg/go-mod`、`<cache>/pkg/go-build` | 保留 | 保留 | `go clean -modcache` 和 `go clean -cache` 可分别清理。并发清理未实测。 [Go 文档](https://pkg.go.dev/cmd/go#hdr-Remove_object_files_and_cached_files) |
| Yarn，Classic 缓存在 `<cache>/pkg/yarn-classic`，受管全局目录在 `<data>/global/yarn`。Berry 遵循项目配置。 | 保留 | 保留 | 两代都有 `yarn cache clean`，并发清理未实测。 [Classic](https://classic.yarnpkg.com/en/docs/cli/cache) · [Berry](https://yarnpkg.com/cli/cache/clean) |
| Bun，`<cache>/pkg/bun` | 保留 | 保留 | `bun pm cache rm` 会删除使用 Bun 全局 store 的项目可能链接到的文件。并发清理未实测。 [Bun 文档](https://bun.com/docs/pm/cli/pm#cache) |
| Deno，`<cache>/pkg/deno` | 保留 | 保留 | `deno clean` 清理运行和编译所用的共享缓存。并发清理未实测。 [Deno 文档](https://docs.deno.com/runtime/reference/cli/clean/) |

用户通过环境变量另选的缓存目录、模型客户端的 `<cache>/pkg/models` 和已安装内容均保留。

## GC、卸载与并发 caveat

`Cas::gc_roots` 扫描 SDK 安装、模型快照和暂存技能下的 `.osdk-manifest.json`，另读取 `models/<名称>/snapshots/<快照>/.osdk-model.json`。其他位置的同名模型文件作为普通内容处理。遇到清单损坏、哈希格式错误、根目录或清单是链接、存储目录与清单目录重叠或遍历出错时，扫描会在删除前停止。

首次运行时允许根目录尚未创建。检查目录重叠时会解析已存在的祖先，遇到断链或无法解析的 `..` 则停止。扫描不跟随链接。允许清单目录内的链接、指回同一棵树的投影和模型的 `current` 别名。其他链接可能隐藏清单，会使回收停止。符号链接目标末尾符合 CAS 布局时，相应哈希也受保护。

只有 `<store>/<aa>/<bb>/<hash>` 下的普通文件才可能被回收。文件名必须是 64 位小写十六进制哈希，前四位与两级目录名 `aabb` 一致。GC 跳过链接、临时文件（包括 `.tmp` 和 `.tmp-<pid>`）及其他路径。扫描核对文件名和引用，不重新计算文件内容的哈希。

`osdk prune` 及卸载、删除快照后的自动回收在扫描前独占 `<store>/.osdk-gc.lock`，到删除结束才释放。SDK 和技能写入文件树、模型发布时，从首个对象写入前到清单可见为止持有共享锁。模型发布会持锁到重命名和回滚结束。多个发布者可以同时工作。

有项目登记、下载、版本或快照锁时，最后才取 CAS 锁。持锁期间只做同步操作，文件关闭时释放。不要删除锁文件，以免其他进程锁住另一个文件。预览不会创建或获取锁，可能看到正在写入的内容。

模型项目引用登记和快照删除共用 `<data>/model-refs/registry.lock`。项目 prune
只在本项目的弃用快照中选候选。新物化的快照在 manifest 中写入 `prune_eligible`，
旧快照的默认值为 false。补登记或原地修复旧快照时保留这一保护。无法读取的项目登记
或清理时遇到无法读取的锁会使清理停止。要删除当前快照，
同名目录里的快照必须都能清理且无视图成员。保留的快照继续用自己的 manifest
保护 CAS blob。项目目录暂时不可达或搬迁时，原登记继续保护快照。
用 `unuse --keep-snapshot` 保留的快照键原子写入同名模型目录内的 `.osdk-kept.json`。
显式 `model remove` 删除目录时一并清除保留记录。

这套协调依赖文件系统支持文件锁，且所有参与进程遵循同一协议。避免与旧版或外部程序同时写入。GC 只能看到当前配置的清单目录。使用不同数据目录或安装目录的独立环境应各用各的存储目录。

`prune --dry-run` 和实际回收都调用 `Cas::gc_candidates`。预览按哈希排序，最多打印 20 行对象哈希和长度，仅汇总时计入其余对象。执行时会重新扫描。

GC 保留空的分片目录。删除文件失败时命令报错并停止，已删除的对象不会恢复。
