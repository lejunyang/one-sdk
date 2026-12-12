# `osdk rust`

管理 osdk 隔离 rustup 状态中的组件、target、目录 override 和链接 toolchain。

```bash
osdk rust component add|remove|list [NAME] [--toolchain TOOLCHAIN]
osdk rust target add|remove|list [NAME] [--toolchain TOOLCHAIN]
osdk rust check [--repair]
osdk rust override import|export [PATH]
osdk rust toolchain link <NAME> <PATH>
```

- `component/target add|remove` 需要名称；`list` 不需要。`--toolchain` 默认 `stable`。
- `check` 比较隔离 rustup 状态与 osdk marker；`--repair` 修复陈旧/缺失 marker。
- `override import [PATH]` 读取隔离 rustup 为目标目录登记的覆盖，从该目录向上查找并写入最近的
  osdk 项目配置（含外部绑定的配置）。省略 `PATH` 时从当前目录开始。找不到项目配置时会报错。
- `override export` 把当前 osdk Rust pin 显式写成 rustup override。
- `toolchain link` 将本地路径登记为 osdk/rustup toolchain。
- 项目声明 `rust = "stable"` 时使用隔离 rustup 的 stable 渠道，可用
  `osdk install rust@stable` 安装。
- 目标短名由隔离 rustup 解析，例如 GNU Linux 上的 `stable-gnu`。若实际工具链已经
  被 rustup 移除，运行相应的 `osdk install` 恢复。已有工具链也会补齐显式请求的
  `components` 和 `targets`，离线运行安装命令时两者须已齐全。
- 在项目的 `[tools]` 里用完整登记名选择本地工具链，例如 `rust = "local-dev"`。
  可以运行 `osdk exec -- cargo build`、使用已激活的 shell，或在 `osdk reshim` 后使用
  Cargo shim。osdk 为这些运行入口设置 `RUSTUP_TOOLCHAIN`。链接工具链缺少 Cargo 时，
  隔离 rustup 从已安装的发布渠道借用 Cargo，编译仍使用链接工具链的 `rustc`。

```bash
osdk rust component add clippy --toolchain 1.98.0
osdk rust target add x86_64-pc-windows-gnu --toolchain 1.98.0
osdk rust check --repair
```

持久 Rust 版本、components、targets、profile 写在 `[tools].rust`，见
`reference/configuration/tools.md`。`targets` 只声明宿主额外需要安装的交叉目标。

Rust source probe 使用通用 stable manifest，只负责排序。安装 toolchain 或执行
`component/target add` 时，osdk 会依次用每个候选源运行完整 rustup 命令；目标版本在
首选镜像缺失或下载失败时自动回退。pin 仍是“优先尝试”，不是“禁止回退”。
