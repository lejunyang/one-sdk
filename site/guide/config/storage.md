# 目录与存储

osdk 的状态都放在三个可覆盖的根目录下：数据、缓存和配置。本页列出默认位置与派生目录，以及安装文件如何经由内容寻址存储（CAS）物化。缓存的查看与回收见[缓存与清理](../maintenance/cache)。

## 目录布局与覆盖

| 用途 | Linux 默认位置 | 环境变量 |
| --- | --- | --- |
| 数据根 | `~/.local/share/osdk` | `OSDK_DATA_DIR` |
| 内容存储 | `<data>/store` | `OSDK_STORE_DIR` |
| SDK 安装 | `<data>/installs` | `OSDK_INSTALL_DIR` |
| 缓存根 | `~/.cache/osdk` | `OSDK_CACHE_DIR` |
| 配置目录 | `~/.config/osdk` | `OSDK_CONFIG_DIR` |

派生目录：

```text
<data>/models                模型快照
<data>/shims                 命令 shim
<data>/rustup                隔离 RUSTUP_HOME
<data>/cargo                 Rust backend 的隔离 CARGO_HOME；受控 cargo-binstall 位置
<data>/plugins               声明式 backend
<cache>/downloads            SDK/模型下载文件
<cache>/tmp                  临时解压
<cache>/remote               metadata 与证明缓存
<cache>/sources              来源测速缓存
<cache>/pkg                  下游工具原生缓存
```

配置目录下还有两类派生状态：`<config>/trusted-configs.toml` 保存项目配置的
信任记录（见[项目配置信任](./trust)），`<config>/projects/<root-id>/` 保存外置
项目绑定的 `project.toml`、`osdk.toml` 与 `osdk.lock`（见[外置项目配置](../project/external-config)）。

`OSDK_BIN_DIR` 属于 osdk 二进制安装脚本，不是 SDK 状态目录；不要把它与
`OSDK_INSTALL_DIR` 混用。

安装脚本会在安装完成后询问 `OSDK_CONFIG_DIR`、`OSDK_DATA_DIR` 和 `OSDK_CACHE_DIR`，
并把选定值写进所选 shell 的启动文件，因此这三项通常不必手工设置。详见
[安装后的 shell 配置](../start/installation#安装后的-shell-配置)。

## CAS 与物化

验证、解压后的 SDK 文件和模型文件按 BLAKE3 内容哈希写入 CAS，路径形如
`store/<前2位>/<第3-4位>/<完整hash>`。安装/快照 manifest 记录相对路径、hash、Unix
mode 和 symlink 目标，再把对象物化到版本目录。

`settings.link_mode` 或 `OSDK_LINK_MODE` 接受：

| 模式 | 行为 |
| --- | --- |
| `auto` | 同文件系统优先 hardlink，再 reflink、copy；跨文件系统尝试 reflink 后 copy |
| `hardlink` / `hard` | 优先硬链接，失败回退 copy |
| `reflink` / `clone` / `cow` | 优先写时复制克隆，失败回退 copy |
| `copy` | 普通字节复制 |
| `symlink` / `sym` | 显式符号链接；失败不回退，且 `auto` 永不选择它 |

在 Unix 上，osdk 按 SDK 解压文件和技能暂存文件进入 CAS 时的权限处理。
如果内容与已有对象相同、权限不同，osdk 会单独复制这个文件，即使指定了 `hardlink` 或 `symlink`。

暂存技能时，osdk 只读取路径和内容，再创建新文件。新文件的权限受 `umask` 影响，不继承源文件的执行位。
例如，`umask` 为 `022` 时，源文件即使是 `0755`，暂存后通常也只有 `0644`。

如果存储的文件已损坏，而沿用其权限会给替换副本增加读写权限，或改变所有者、所属组，osdk 会报错并停止修复。

SDK/模型 CAS 不包含不同 package manager 的原生缓存；后者格式互不兼容，见
[原生缓存语义](../tools/package-managers#原生缓存语义)。
