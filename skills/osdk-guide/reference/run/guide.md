# `osdk run`

执行 `[tasks]` 中的项目任务。任务从继承的 PATH 撤下外层激活插入的一段，
再叠加当前目录的工具。其余条目保持顺序和出现次数。
任务在 `env` 指定 `PATH` 时，shell、argv 和 Lua 都直接使用这份路径，Windows 也接受 `Path`。
Zsh 在激活前已启用自动去重时，被激活暂时前置的目录也会恢复原位。
任务子进程换目录后再次调用 osdk 时，以恢复后的 PATH 为基础。
若在激活或继承后才去重，见 [activate 的恢复限制](../activate/guide.md)。

外层激活设置、当前项目已不用的变量会恢复到激活前的值，原本未设置的会被移除。
没有激活 shell 时，跨项目嵌套任务也会撤下外层任务注入的 `JAVA_HOME`，保留原来的空值或未设置状态。
要传递指定的 JDK，请在任务的 `env` 中直接设置 `JAVA_HOME`，不要写 osdk 的管理记录。

```bash
osdk run <TASK> [--dry-run] [--no-deps] [-- ARGS...]
```

| 参数 | 语义 |
| --- | --- |
| `<TASK>` | 名字、alias 或 monorepo 的 `//path:name` |
| `--dry-run` | 展示解析后的步骤与 freshness 判定，不执行 |
| `--no-deps` | 跳过应用依赖 `[deps]` 自动兑现；不跳过 task 的 `depends` 或 `tools` |
| `-- ARGS...` | 传给任务参数解析器；`--` 停止 osdk 自身选项解析 |

```bash
osdk run ci
osdk run ci --dry-run
osdk run test -- --nocapture
osdk run //packages/ui:build
```

只有 `osdk run <name>`，没有裸 `osdk <name>`。执行前会验证未知依赖和依赖环；
`depends` 按拓扑顺序运行且每项最多一次，`{ tasks = [...] }` 并行并等待全部结束。
`run_post` 只要正文开始过就执行，包括正文失败；依赖失败或 freshness 跳过时不执行。

`mtime` 和 `hash` 增量任务会在 `run` 等任务定义改变或缺少成功记录时重跑。
哈希命中时还要求每个正向 `outputs` 模式都有未被 `!` 模式排除的匹配文件。
指向现有普通文件的符号链接也算匹配，断链视为产物缺失。
实参与上次成功运行相同才可能跳过。省略参数与显式传入相同默认值等效。
`--dry-run` 用相同的实参判定。实参只传给命令行点名的任务。

任务组内共享依赖只执行一次。前置任务失败会跳过依赖它的成员。独立分支最多八路并发，
嵌套图重叠时按顺序执行以避免重复。组内任务的 `run_post` 和超时同样生效。
`wait_for` 可以跨分支排序，包括前置任务和嵌套的任务组。各任务内步骤顺序保持不变。
等待的目标不在这组任务及其依赖中时，这组任务仍可并发。

任务的 `tools` 列表引用 `[tools]` 键。运行前 osdk 会检查整个任务图，只安装尚未就绪的
显式依赖，包括标记为 `lazy = true` 的工具；不会分析 shell 命令来猜依赖。未知或平台
不匹配的工具会在任何安装和任务命令开始前报错。`tools` 里的工具安装后仍缺失则任务报错；
其余已声明但未安装的工具只在 stderr 提示并被跳过，不阻止任务。

任务正文可用 shell、argv、脚本文件或 Lua。字段全集见
`reference/configuration/tasks.md`，runner 默认见
`reference/configuration/task.md`，完整 Lua 指引见本目录的 [lua.md](lua.md)。
