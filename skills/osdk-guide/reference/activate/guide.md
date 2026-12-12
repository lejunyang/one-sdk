# `osdk activate`

打印 shell 集成代码，由当前 shell 执行后按目录自动刷新工具环境。

```bash
eval "$(osdk activate bash)"
eval "$(osdk activate zsh)"
osdk activate fish | source
osdk activate powershell | Invoke-Expression
```

语法：`osdk activate <SHELL>`。支持值以当前版本 `--help` 为准；常用为 bash、zsh、
fish、PowerShell。命令只打印代码，不直接修改 profile。

每次刷新原位替换 osdk 实际插入的 PATH 段。已有的同名路径（含持久 shims）和之后加入的
目录（如 venv）保持顺序和出现次数。`OSDK_ADDED_PATH` 记录插入段，
`OSDK_ADDED_PATH_MATCH` 记录该段的匹配序号和总数。`deactivate` 撤下插入段并恢复变量。
Zsh 在激活前已启用 PATH 自动去重时，`OSDK_ZSH_PATH_MOVED` 记录暂时前置的原有目录和位置，
切出项目或停用会将这些目录放回原位。Bash、Zsh、Fish、PowerShell 子会话继承这份记录后，
刷新和停用也保留用户对普通目录最后一份的删除。若在激活后，或从其他 shell、`osdk exec`、任务继承
已插入工具目录的 PATH 后才启用去重，可能折叠原有目录（包括 shims）。osdk 只恢复激活时
记录的条目。常用去重时，在未继承激活状态的新 Zsh 会话里先执行 `typeset -U PATH path`，再激活。
任务子进程带 `OSDK_TASK`，shell hook
在任务项目根（`OSDK_TASK_ROOT`）之内主动避让，避免覆盖任务注入的环境；离开后照常激活。相关配置为 `[tools]`、`[settings.shims]`、模型
provider 的 `[sources.<provider>].env/env_force`。

Fish 中可选保存变量不存在不构成失败；成功激活的片段应返回零状态。
