# `osdk cache`

查看或清理共享下载缓存与下游包管理器缓存；不等同于 store GC。

`cache fetch` 需要可信来源的 64 位十六进制 SHA-256 和公开 HTTPS 地址。单文件最多 4 GiB，普通链接要求同源跳转，GitHub Release 允许跳转一次到官方资源域名。目标已存在时必须校验一致。`--offline` 可用目标文件或下载缓存。目标放在缓存目录外，首次下载预留两份空间。

| 子命令 | 语义 |
| --- | --- |
| `fetch <URL> --sha256 <HEX> --output <FILE>` | 下载普通数据文件，校验后另存，不安装或解压 |
| `dir` | 打印共享缓存目录 |
| `env` | 打印 uv/pip/npm 等下游缓存重定向变量 |
| `clean` | 删除下载归档和 uv/pip 缓存，保留 CAS store 与安装 |
| `prune` | 委托受管 uv 回收它判定未使用的条目 |

```bash
osdk cache fetch https://downloads.example.org/v1/image.img --sha256 "$SHA256" --output image.img
osdk cache dir
osdk cache env
osdk --yes cache clean
osdk cache prune
```

`clean` 更彻底，之后可能重新下载；`prune` 更保守且没有 dry-run，因为底层 uv prune
没有可忠实映射的预览模式。回收 osdk store 中不再引用的对象使用一级命令 `osdk prune`。
缓存目录路径可由 `OSDK_CACHE_DIR` 覆盖；下载副本保留策略使用下文的 `[settings.download_cache]`。
清理 uv 缓存时，受管 uv 0.13.1 或更新版本会等待同一缓存上的安装结束。
受管 uv 不可用，或版本在 0.8.19 至 0.13.0 之间时，`clean` 先尝试取得 uv 的缓存锁。
缓存正忙时以非零状态退出，等安装结束后再重试。`cache prune` 需要受管 uv 0.8.19 或更新版本。
使用 pip 时，先等安装结束再运行 `cache clean`。pip 没有共享清理锁，`--yes` 仍会显示风险提示。
两个命令只维护 osdk 管理的路径，保留通过 `UV_CACHE_DIR` 或 `PIP_CACHE_DIR` 另选的目录。
相对的 `OSDK_CACHE_DIR` 以启动 osdk 时的工作目录为准，即使 uv 设置了 `UV_WORKING_DIR`。

## 下载副本保留策略

默认仅为 osdk 自有的 SDK 归档和模型下载副本保留最多 **2 GiB**，超过 **7 天**未用于安装/拉取的副本会在维护时回收。容量限制不阻止下载或安装更大的文件：正在使用的临时文件可以超出预算，校验、内容存储提交及安装后处理全部成功后，超预算单文件立即删除下载副本。没有后台定时器；维护在安装/拉取前后及显式 `cache trim` 时触发。

```toml
[settings.download_cache]
max_size_bytes = 2147483648  # 默认 2 GiB；0 = 成功后不保留；"unlimited" = 不限容量
max_age_secs = 604800       # 默认 7 天；0 = 禁用年龄回收
```

容量也接受 `"2GiB"`、`"2GB"` 等整数单位（GiB 为二进制，GB 为十进制）。

```bash
osdk config set --global download_cache.max_size_bytes 0
osdk config set --global download_cache.max_age_secs 0
osdk --download-cache-max-size 2GiB model sync qwen
osdk cache status --json
osdk cache trim --dry-run --json
osdk cache trim
```

`OSDK_DOWNLOAD_CACHE_MAX_SIZE` 与 `--download-cache-max-size` 可覆盖容量；CLI 优先。`config get` 显示规范的字节数或 `unlimited`。超过总预算时按最近安装/拉取使用时间回收，不使用文件系统 atime。容量 0 不禁用临时下载；安装失败或中断的文件及 `.partial`/验证器暂存保留供重试，最近使用/partial 写入后的 10 分钟受保护，之后可因容量/年龄策略回收。`status` 分别报告完成副本、重试文件、受保护的重试字节和未登记的旧缓存。

所有本版本的安装/拉取持跨进程共享锁直到发布/回滚结束；任何事务在进行时清理整体延后，报告 `busy` 和实际超限，每次成功的事务结束都会再尝试维护；忙碌/中断导致延期时由后续安装/拉取或 `cache trim` 再触发。不会强删在用文件。离线不执行安装前或失败后的自动回收，但成功消费的下载副本仍遵守容量预算（包括 0）。已存在且尚未由安装/拉取登记的旧下载只报告为 `unmanaged_bytes`，不自动迁移或删除。

CAS、已安装 SDK/模型、索引 metadata、下游原生包缓存均不计入该预算。`allocated_bytes` 在 Unix 上按分配块估算；回收上界排除多硬链接 inode，reflink 共享等仍可能降低实际释放量。不能把路径的逻辑大小当作实际可释放磁盘空间。已知 HTTP 长度会另行检查可用空间；未知长度、并发写入、解压和 CAS 复制仍可能耗尽磁盘。

模型快照的两个 manifest 与 CAS blob 完整时，离线拉取可验证并重建所记录的文件集，即使下载副本和远端 metadata 已删。离线 alias 使用最近记录的匹配快照，不能判断服务器是否已更新，也不能补出记录之外的文件。缺失/损坏 blob 或 manifest 明确失败，不联网。修复只恢复缺失文件；遇到额外或已修改的数据会保留原状并报错，不擅自覆盖。发布或 `current` 记录失败会回滚旧快照。`model remove` 或 CAS GC 已删除唯一内容时无法冷恢复。SDK 归档重装仍需保留归档或联网；原生管理器的离线依赖仍由其自身协议决定。
