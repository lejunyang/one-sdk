# 构建期 Cargo 源选择

这一页讲的是本仓库自己构建、测试时从哪里取 crate，不是 osdk 的 Cargo 工具
backend。后者见 [Cargo 开发工具实现](cargo-tools.md)。

## 为什么不在仓库里钉死一个镜像

仓库曾经在 `.cargo/config.toml` 里固定 `[source.crates-io]` 指向一个镜像。问题是
一个端点抖动会让所有 Cargo 调用一起失败，包括只用到 `Cargo.lock` 里已有 crate 的
构建。换一个镜像只是把同一个单点换掉，没有解决“选了一个当下不通的源”这件事。

现在根 `.cargo/config.toml` 只保留与源无关的设置（`[net] git-fetch-with-cli`、
`[resolver] incompatible-rust-versions`）。镜像由 osdk 每次现场选，选中的源只对当前
命令生效，不写进仓库，也不写进用户的 Cargo 配置。

## 选源机制

`scripts/cargo-source.py` 不自己测速、不自己排序，只做三件事：

1. 从本仓库 `Cargo.lock` 取一个精确版本的 crates.io 包。首选 `anstyle-parse`：它很小、
   没有 build script，而且已经在锁文件里；如果将来它被移除，就按 `(name, version)`
   排序取第一个带 checksum 的 registry 包。
2. 在一个祖先范围之外的临时项目里只声明所需 Rust，执行已发布的
   `osdk --yes --refresh-sources lock cargo:<name>@<version>`。排序、测速和归档预检
   都由 osdk 的 `cargo:` backend 完成。
3. 读回临时项目 `osdk.lock` 里 schema 4 的
   `platforms.<平台>.tools."cargo:<name>".native.source`。这是 osdk 回放时自己使用的
   字段，所以不需要解析面向人的输出，也不会出现“脚本算出来的源和实际下载用的源不是
   同一个”。

读到的源必须是 `sparse+https://` 且不含凭据，否则直接失败。官方索引
`sparse+https://index.crates.io/` 是合法结果：它不需要任何 replacement，命令按原样
执行。

## 本地：临时 `--config`

本地选源还继承调用方实际生效的 osdk 配置目录：`OSDK_CONFIG_DIR` 设了就沿用；没设时按
平台默认解析（Linux 的 `$XDG_CONFIG_HOME/osdk` 或 `$HOME/.config/osdk`，macOS 的
`$HOME/Library/Application Support/osdk`，Windows 的
`%APPDATA%\osdk\config`）。解析方式与 osdk 用的 `directories` 对齐：Windows 上取的是
Roaming AppData 的 Known Folder，不是 `APPDATA` 环境变量——受管或已激活的环境可能改写
或清空 `APPDATA`，读变量会把 bootstrap CLI 指到调用方 CLI 从不使用的目录；Unix 上
`HOME` 缺失时回退到 passwd 里的 home，与 `directories` 一致。
`osdk source pin` 在没有显式设置目录时保存的选择因此仍然生效。CI 的 `prepare` 继续从空
配置开始，runner 的 SDK 状态不会混进 job。

本地任务通过 `run` 模式执行。辅助脚本生成一个临时 `config.toml`，把
`[source.crates-io] replace-with` 和 `[source.osdk-selected] registry` 写进去，然后用
`cargo --config <临时文件>` 启动原命令。临时文件随进程结束消失，日用
`~/.cargo/config.toml`、`CARGO_HOME` 和仓库锁文件都不变。Cargo 的退出码原样返回。

`--config` 放的位置取决于子命令：内建子命令（`build`、`test`、`check`、`fetch` 等）
接受全局参数，放在子命令之前；`clippy`、`fmt`、`nextest` 这类外部子命令会把尾部参数
转发给内层 Cargo，所以放在子命令之后。写错位置时 Cargo 仍会启动，只是内层看不到选中的
源。

`test-workspace.py`、`windows-wine-tests.sh`、`linux-distro-detection.sh`、
`container-smoke.sh` 和 `test-node-migration-rollback.py` 内部还会启动 Cargo。它们
读取 `OSDK_CARGO_SOURCE_CONFIG`，把它显式传给内层命令；Wine 脚本在隔离的
`CARGO_HOME` 里把同一段配置合并进复制过来的 config，已有生成块会被替换而不是再追加一份。
盲目追加会让同一个文件出现两个 `[source.crates-io]`，Cargo 在启动前就以重复键拒绝整个
配置（实测退出码 101）。合并后更深一层的子进程也能读到选中的源。当
`OSDK_WINE_CARGO_HOME` 指向工具链自己的 cargo home 时，脚本既不复制也不改写用户的文件，
而是把 `--config` 放在命令行上。

复制进隔离 `CARGO_HOME` 的还有调用方的 `credentials.toml` / `credentials`，并保留文件
权限。Cargo 从同一个 home 读 registry token，只复制 config 会让需要认证的公司源在依赖
下载阶段报 `no token found`（实测退出码 101）。可复用的目标 home 会保留上次运行的文件，
所以复制按调用方当前的文件集合同步：存在的文件照抄并保权限，调用方已删除的那个从目标
home 移除。否则把 token 从 `credentials` 迁到 `credentials.toml` 后，旧 `credentials` 仍在，
Cargo 会提示两份并存并优先用旧文件，继续发送过期 token（实测 401）。共享 home 时脚本不
复制也不改写，原文件和权限保持不动。

`prepare` 在目标 `CARGO_HOME` 里写一份 `.osdk-cargo-source.json`，记录这次选中的索引，
包括官方索引。官方索引不需要 replacement，所以不能只靠配置块判断“准备过没有”：没有块
既可能是官方源，也可能是从未准备。`run` 先读这份记录，再回退到旧版 `prepare` 留下的、
带分隔标记的配置块；两者都没有才现场选源。CI 因此只选一次，后续任务和脚本子进程共用
同一个源；用户自己的 source、registry 配置不会被误当成这个块。

## CI：一次准备，后续共用

CI 和发布构建不走本地 `--config` 这条路径。每个 Rust job 先写一个只声明所需 Rust
（需要时加 Python 3.12）的最小项目，用检出的 `uses: ./` 安装已发布的 osdk，再在第一次
Cargo 下载之前执行 `python scripts/cargo-source.py prepare`。`prepare` 把选中的
source replacement 合并进这个 job 的托管 `CARGO_HOME`；之后直接调用的 `cargo`、被任务
包装的脚本，以及脚本里的子进程都读同一份配置。

最小项目放在检出目录之外（普通 job 用 `$RUNNER_TEMP`，容器 job 用容器内的 `/tmp`），
避免 osdk 顺着祖先目录读到仓库自己的 `osdk.toml`。已发布的 CLI 只负责引导：被构建和测试
的二进制始终来自当前检出。`crates` 发布 job 是例外，它固定使用官方 crates.io 索引、不参与
选源——镜像可能落后于刚发布的 osdk-core，而 osdk-cli 用 `=version` 钉住它。

## 原生配置优先

如果当前目录的各级祖先、`CARGO_HOME`、用户原始 `CARGO_HOME`（`OSDK_ORIG_CARGO_HOME`）
里的 Cargo 配置已经声明了 source、registry 或凭据，或者环境里设置了对应的
`CARGO_SOURCE_*`、`CARGO_REGISTRIES_*`、`CARGO_REGISTRY_*`，辅助脚本不注入公共镜像，
直接按原样执行。给私有 registry 盖一个公共镜像会要么装不上、要么把私有包名发到错误的
地方。

受管任务环境会把 `CARGO_HOME` 改成 osdk 自己的目录，贡献者写在 `~/.cargo/config.toml`
或显式 `CARGO_HOME` 里的源本来会因此不可见。CLI 在构造任务环境时先把调用方的值记进
`OSDK_ORIG_CARGO_HOME`，并用 `OSDK_ORIG_CARGO_HOME_PRESENT` 区分“显式设过”和“本来没
设”；已经激活的 shell 已有这份快照时保持原样。辅助脚本据此判断：

- 有 `OSDK_ORIG_CARGO_HOME_SET` 时，只读原始位置——显式路径，或调用方本来没设时的平台
  默认 `~/.cargo`（Windows 用 `USERPROFILE`）。托管目录是 osdk 自己的，不代表用户配置。
- 没有这份记录时，当前 `CARGO_HOME` 就是调用方的有效位置；CI 的 `prepare` 显式指定了
  job 的 `CARGO_HOME`，所以不会去读 runner 的 `~/.cargo`。

进入原生分支后，辅助脚本把子进程的 `CARGO_HOME` 还原成调用方的值（原本没设就删掉），
这样 Cargo 和脚本里的子 Cargo 真的读到原配置和凭据，而不是一个空受管目录。祖先目录里
的配置不受 `CARGO_HOME` 影响，不需要还原。

任务环境的 `PATH` 把 osdk 的 shim 放在最前，而 shim 启动真正 Cargo 之前会把
`CARGO_HOME` 改回 osdk 的受管目录。只还原子进程的 `CARGO_HOME` 不够：真正执行的 Cargo
仍然读到受管目录。辅助脚本因此跳过 shim，直接选择工具链自己的 Cargo（Unix 上 shim 是指向
`osdk-shim` 的符号链接，Windows 上 shim 是无扩展名的副本、真实 Cargo 是 `cargo.exe`），
并把它所在的 `bin` 放到 `PATH` 最前。直接调用的 Cargo 和脚本内部再启动的 Cargo 都不再经过
shim；受管 Rust 的选择、真实退出码和 stdin 保持不变。

环境变量按完整键名判断，不用宽前缀：`CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse`
只是索引协议，不构成“用户已经选好了源”，不能因为它就静默关闭选源。凭据文件只有在同时
出现 `[registries.*]` 或 `[registry]` 时才视为私有 registry 场景。

## 失败关闭

全源失败、锁文件缺 `source`、schema 不符、平台条目有歧义时，辅助脚本以非零退出，
Cargo 不会启动。调用方不会拿到一个“命令跑了但用的是默认源”的假成功。

## 验证

`scripts/test-cargo-source.py` 覆盖锁文件解析、原生配置判断、配置合并、进程接线，以及
`run` 模式复用 `prepare` 结果而不是二次选源。原生分支的用例同时断言选源器没有被调用、
子进程拿到的 `CARGO_HOME` 是调用方的原始值；其中一条用真实 Cargo 执行
`config get --show-origin`，证明最终读到的确实是原配置。真实 `osdk run` 入口的用例用
受审提交构建的 CLI 和真实 shim，覆盖默认 HOME、显式 `CARGO_HOME`、已激活 shell 快照和
prepare 环境；直接任务和脚本子 Cargo 都断言最终读到调用方的源。直接调用 shim 的对照会因
它覆盖 `CARGO_HOME` 而报 `source` 未设置，证明这组用例确实经过 shim。另一组用例在同样
四个环境里把带 token 的公司源和 `credentials.toml` 放在调用方 home，经真实 `osdk run` 的
直接任务和脚本子 Cargo 对回环 `auth-required` registry 真实下载：断言 token 到达索引和
归档请求、原文件 hash 不变、受管 home 没有凭据（prepare 环境则用另一路无凭据镜像，受管
home 的源与公司源不同）。直接调用 shim 时同一 fetch 因受管 home 只有源、没有 token 而以
401 失败，是该组的红色对照。默认配置目录的用例实际执行 `osdk source pin` 和 `osdk source add`，再用同一
真实 CLI 读取；Linux 按 XDG 目录断言，macOS 按 `~/Library/Application Support/osdk`
断言，两边都以隔离空目录看不到 `[pinned]` 和自定义源为红色对照。Windows 的 Known
Folder 映射由只读用例覆盖；真正写入默认配置的用例只在一次性身份里执行。具名任务
`osdk run cargo-source-windows-config` 自己设置写入 opt-in，严格入口再依次确认当前是
Windows、调用方没有覆盖 `OSDK_CONFIG_DIR`，以及目标确实可丢弃：Wine 下解析出的目录按
盘符映射后必须位于 `WINEPREFIX` 内，原生 CI runner 以 `GITHUB_ACTIONS` 加
`RUNNER_TEMP` 认定。任一条件不足、用例被跳过或没有执行用例都以非零退出，并给出可执行
方法；普通 checkout 不会改写日用配置。该用例经真实的 `_bootstrap_env` 继承 Known
Folder，断言 HOME/XDG 已隔离、pin 与自定义源都可见。CI 的 Windows 测试 job 只在一次性
runner 边界清除 Action 导出的 `OSDK_CONFIG_DIR`，再调用同一个具名任务；普通
`cargo-source-check` 仍可按平台跳过且不写用户配置。Wine
隔离 `CARGO_HOME` 的用例让
真实 Cargo 解析合并后的配置；把合并换回盲目追加时，同一文件出现重复键，Cargo 以 101
退出，这是该用例的红色对照。凭据用例用回环 HTTPS 起一个 `auth-required=true` 的
sparse registry，把 config 和 `credentials.toml` 放在 HOME 默认位置及显式 `CARGO_HOME`
各跑一次，经辅助脚本原生分支、Wine home 准备，再用真实 Cargo 下载：断言索引和归档请求
都带上 token、原文件 hash 不变、复制后的权限仍是 600。去掉复制凭据那一步时，同样两次
下载都以 101 失败（`no token found`），这是该用例的红色对照。复用同一目标 home 的用例
再走一遍迁移与轮换：旧 `credentials` → `credentials.toml` 并换 token、同名再换、反向
迁回、以及调用方删除全部凭据；每阶段清空目标下载缓存后真实 fetch，断言索引和归档只用
当前 token，删除后失败且旧 token 不再发送。留下旧副本时同一断言变红。选源本身是 mock 的：这组
测试证明脚本的行为，不证明线上哪个镜像可用；真实选源的证据来自实际执行 `osdk lock` 的
输出，两者分开记录。
`osdk run cargo-source-check` 是这组测试在任务清单里的名字。GitHub CI 的三平台测试 job
在 `test` 之后执行同一条命令，本地门禁与远端门禁因此是同一组检查；脚本在 `unittest`
跑完 0 个用例时以非零退出，避免改名或漏发现把门禁变成空跑通过。

CI 在只声明最低 Rust 版本的临时项目里定位 Cargo，检查同目录的 rustc 版本，
再把工具链的 bin 目录放到缓存步骤的 PATH 开头。编译时通过 `--cargo` 传入这个可执行文件，
避免 shim 在仓库目录里选中开发用的新版 Rust。

本地 MSRV 任务另外传入 `--rust-toolchain 1.91.1`。辅助脚本执行
`rustup which --toolchain 1.91.1 cargo` 取得真实 Cargo，再把其 `bin` 放到 `PATH`
最前，使 Cargo 及同目录的 rustc 都固定为最低版本。只用
`rustup run 1.91.1 python ...` 无法约束 Python 随后从 `PATH` 启动的 Cargo。回归用例把
错误版本放在 `PATH` 最前，断言最终启动的是解析出的 Cargo，子进程看到的首个 rustc 也来自
同一目录。
