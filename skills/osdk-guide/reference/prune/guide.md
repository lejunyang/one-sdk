# `osdk prune`

仅回收 SDK 安装、模型快照和暂存技能都未引用的 CAS 对象。保留其他文件和临时文件。遇到扫描失败、清单损坏、链接可能隐藏清单或目录重叠时停止。清理会等待本版 osdk 的发布操作完成。避免同时运行旧版或外部写入程序，不同数据目录或安装目录的环境不要共用一个 store。清理当前项目已弃用的模型快照用 `osdk model sync --prune`。

```bash
osdk prune [--dry-run]
```

先用 `--dry-run` 只读预览。按哈希顺序最多列出 20 个对象及其大小，总数和逻辑字节数包括所有候选。实际释放的空间可能更少。执行 `osdk prune` 需确认，确认后会重新扫描。

其他清理命令各有用途。

- `osdk cache clean` 清理下载归档与受管 uv、pip 缓存。
- `osdk cache prune` 委托受管 uv 回收未使用的 uv 缓存。用法见 [cache](../cache/guide.md)。
- `osdk container prune`：清宿主容器运行时的指定类别。

无专属配置；store 路径可用 `OSDK_STORE_DIR` 覆盖。
