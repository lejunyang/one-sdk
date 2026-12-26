# `osdk prune`

仅回收 SDK 安装、模型快照和暂存技能都未引用的 CAS 对象。保留其他文件和临时文件。遇到扫描失败、清单损坏或目录重叠时停止。等安装和模型发布结束后再清理。清理当前项目已弃用的模型快照用 `osdk model sync --prune`。

```bash
osdk prune [--dry-run]
```

`--dry-run` 仅输出演练提示。该命令不等同于：

- `osdk cache clean` 清理下载归档与受管 uv、pip 缓存。
- `osdk cache prune` 委托受管 uv 回收未使用的 uv 缓存。用法见 [cache](../cache/guide.md)。
- `osdk container prune`：清宿主容器运行时的指定类别。

无专属配置；store 路径可用 `OSDK_STORE_DIR` 覆盖。
