# `osdk reshim`

根据所有已安装工具的 inventory 重新生成 shim 启动器。

```bash
osdk reshim
```

无命令专属参数。它不会重新下载或重装工具。命令冲突、include/expose/exclude 策略来自
`[settings.shims]`，见 `reference/configuration/settings.md`。

`reshim` 还会补齐已有 Node 随附 npm 和独立 npm 的共享 prefix 默认配置，
让未激活 shell 中直接调用原始 npm 也默认安装到 `data/global/npm`。不搬迁旧包、
不修改用户 `.npmrc`；显式 npm 配置仍可覆盖此原生默认值。

Node 归属仅含 `node` 和实际存在的 `corepack`，旧 Node bin 内第三方命令不会
据目录位置自动发布为 Node shim。共享 npm 中的命令照常发布；仅有旧副本时，
先 `doctor` 并按 `reference/node/guide.md` 迁往共享 prefix。reshim 不移动或删除包。

发生命令归属冲突时，先重建所有无冲突命令、清理歧义的受管 shim，最后汇总全部
冲突和各来源路径（托管工具含版本），返回非零退出码。仅原生全局目录间的同名
冲突也会报告；不会任选来源或删包。

典型场景：安装目录已恢复但 shim 缺失，或更改 shim 暴露策略后需要重新发布入口。
若 `doctor --verify` 报告安装文件漂移，应先 `install --force`，不要把 reshim 当修复安装内容。

通过受 osdk 重定向的包管理器（npm/pnpm/yarn/bun/deno）做全局安装或卸载时，
osdk-shim 会在该工具进程退出后自动对账其全局 bin 目录：为新装命令生成 shim、为卸载
命令清理 shim（安装/卸载、甚至手动删除都一样），因此通常**不需要**再手动跑
`osdk reshim`。reshim 仍可作为手动兜底，例如恢复了安装目录、批量重建入口，或更改
`[settings.shims]` 暴露策略后。Go/Cargo 的托管输出目录在 SDK 激活时加入 PATH；`reshim` 也会为其中的原生应用生成入口，项目外不要求选择编译器。rustup proxy 和 SDK 命令仍要求工具链选择。原生输出覆盖的表外目录不会扫描。

全局 npm/pnpm 安装脚本诊断按观察去重；卸载 A 会清理 A 已消失的记录，保留仍存在的 B。
B 的版本、策略和 bin 未变化时，后续重建 B 不会重复同一提示。

托管 npm 共享 prefix 的包在切换 Node 后仍保留；全局 JS 命令按当前 tool_order 选择 Node，不要求独立 npm，不任取已安装版本。项目外缺少选择时可用 `osdk current node --sources` 排查，再主动 `osdk use --global node@<version>`。system 管理器使用原生目录；native addon、固定解释器 wrapper 和 Python 工具环境仍需各自兼容处理。`override_env` 控制缓存覆盖，不控制托管全局目录。


归属明确的已有工具 shim 在无声明目录可以使用原 PATH 上的同名宿主命令；用 `OSDK_SHIM_HOST_FALLBACK=0` 关闭。这个行为在执行时生效，不需要运行 `reshim`。
未选择 Node 或对应包管理器时，共享 npm 目录里的 `corepack`、pnpm、Yarn、Bun
启动器不拦宿主回退。已选 Node 缺少随附 Corepack 时，shim 可用该 Node 运行 npm 全局 Corepack，系统 Node 也适用。
共享 pnpm、Yarn、Bun 下载依赖时同样检查包源。无法确定 Yarn 主版本时保留原生配置。

显式配置 `tool_order=["system"]` 可使用受支持的已有 PATH/home 工具；默认不启用。显式版本及托管锁/frozen 仍保持权威。参见[system 配置、适配器和限制](../configuration/settings.md#system-执行来源)。

自动对账也比较命令集合，快速卸载再安装不依赖目录时间戳一定变化。

即使 tool_order 当前选中 system Node/npm，reshim 也会修复已有托管 Node/npm 的
默认 prefix；不会修改系统安装的 npm 配置。


编排器或沙箱需要知道一个 shim 真正选择的安装时，使用
`osdk which <命令> --json`（见 [which](../which/guide.md)）。它按现有 shim 路由解析，不安装、不执行目标程序或版本探针。
读取 `executable`、`argv_prefix`、`bin_dirs`、`install_roots`、`runtime_env`，
必要时在 `override_insert_at` 位置构建只包含 `launcher_overrides` 的入口目录。
系统候选可能标记 `requires_verification`；不要猜测安装路径，也不要把输出当成沙箱权限授权。
