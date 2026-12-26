# `osdk lock`

把项目工具请求解析为当前平台的精确版本并写入 `osdk.lock`。

```bash
osdk lock [TOOL[@VERSION]...] [-o KEY=VALUE]...
```

| 参数 | 语义 |
| --- | --- |
| `[TOOLS]...` | 为空时锁定项目 `[tools]`；给出时只处理点名请求 |
| `-o, --opt KEY=VALUE` | backend 选项，可重复 |

```bash
osdk lock
osdk lock node@20 python@3.12
osdk lock cargo:ripgrep@14 -o features=pcre2
```

使用原生 Go 源时，先安装受管 Go 再锁定 `go:` 版本。锁文件记录模块与精确版本，原生源标记为 `native`，不写本机策略指纹。回放沿用本机原生设置；代理地址锁也可在不同 GOPROXY/GOPRIVATE 下安装，无需重新锁定。

只把项目声明或显式点名的工具写入 lock；用户全局选择不会混入项目 lock。各平台条目
分开保存。不要手写 lock 内的下载 URL、checksum、安装器身份或私有 replay metadata。

若同一版本的归档工具正在安装，写锁会直接停止并保留原锁文件。等安装结束再重试，
无需删除锁文件或强制重装。未安装的版本仍可正常锁定。

如果提示无法确认 `.osdk-complete`，先检查固定归档安装是否曾被中断。旧安装可能保留在工具目录的
`.osdk-reinstall-*/previous` 中。osdk 不会自动恢复备份，不要手工补完成标记。

写锁时如果清单中登记的 `.osdk-artifact.json` 缺失或有改动，osdk 会保留原锁文件。
先用 `osdk doctor --verify` 确认受影响的版本，运行 `osdk install --force 工具名@版本` 后重试。

项目级 `use` 会在安装成功后自动更新对应工具及其受管 runtime 的 lock 条目；裸项目
`install` 在没有可用当前平台 lock、必须从配置解析时也会自动写入精确结果。显式
`install TOOL...` 仍是一次性安装。手动编辑 `[tools]` 后，或只想解析而不安装时，再显式
运行 `osdk lock`。

shim、激活、`exec`、`where`、`current` 运行的是 lock 记录的精确版本：项目声明（非全局）与
lock 条目的请求文本一致时，收窄到该版本；请求已改（lock 过时）则按新声明选择。锁定版本未
安装时报未安装，运行 `osdk install` 补齐。

相关配置：`[tools]` 见 `reference/configuration/tools.md`。`model` 与 `skills` 有自己的
锁定/同步命令，不由此命令处理。
