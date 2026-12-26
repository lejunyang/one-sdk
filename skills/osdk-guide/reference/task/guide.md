# `osdk task`

查看和编辑项目任务定义，不直接替代 `osdk run`。

| 子命令 | 参数 | 语义 |
| --- | --- | --- |
| `list`（别名 `ls`） | `--hidden` | 列出任务；默认隐藏 `hide=true` |
| `info <TASK>` | 任务名/alias | 显示合并、过滤后的定义 |
| `deps <TASK>` | 任务名/alias | 打印依赖执行顺序 |
| `add <NAME>` | `-r/--run <CMD>` 必填可重复；`-d/--desc`；`--depends` 可重复 | 在项目配置中新增或更新任务 |
| `rm <NAME>` | 任务名 | 从项目配置删除 |
| `edit <NAME>` | 任务名 | 用 `$EDITOR`（可带参数）定位并打开配置 |

```bash
osdk task list --hidden
osdk task info ci
osdk task deps ci
osdk task add lint -r "cargo fmt --check" -r "cargo clippy" -d "Lint" --depends build
osdk task edit lint
osdk task rm lint
```

`task list/info/deps` 是只读查询；执行使用 `osdk run <name>`。配置字段见
`reference/configuration/tasks.md` 和 `reference/configuration/task.md`。

`task add` 编辑最近的项目 TOML。`--run` 替换整个 `run` 字段，步骤按传入顺序执行。
要修改 Windows 专用命令，请在 TOML 中编辑 `run_windows`。显式给出的 `--desc` 替换描述，
重复传入的 `--depends` 整体替换依赖清单。任务已在被编辑的 TOML 中
声明时，省略的选项及 `alias`、`run_post` 等字段保留原值。别名在 TOML 中编辑。
更新任务请用原名。新任务名与生效的别名（包括继承的别名）冲突时，`add` 报错且不写入。
要修改继承任务的原始定义，请编辑声明该任务的 TOML。

`add` 和 `rm` 都支持 `[tasks]` 和内联表 `tasks = { build = "cargo build" }`。
只有新建单命令且无元数据的任务会写成简写字符串。更新简写任务会展开为表，已有任务表
保留原有形式。`add` 和 `rm` 都会在保存前检查合并后的配置。删除覆盖项恢复的别名
不能与现有任务重名。要将 `file` 或 `lua` 任务改为 `run`，编辑声明该命令的 TOML。

项目使用外置绑定（`osdk project add`）时，`add` 与 `rm` 改写绑定目录里的 `osdk.toml`，
不在项目目录新建遮蔽绑定的本地 `osdk.toml`；绑定里的其他任务、工具和锁继续生效。
