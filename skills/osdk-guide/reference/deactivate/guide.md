# `osdk deactivate`

打印移除 osdk shell 集成并恢复原环境的代码。

```bash
eval "$(osdk deactivate bash)"
osdk deactivate fish | source
osdk deactivate powershell | Invoke-Expression
```

语法：`osdk deactivate <SHELL>`。必须让目标 shell 执行输出，仅运行命令本身不会改变
当前父 shell。它按 `OSDK_ADDED_PATH` 和 `OSDK_ADDED_PATH_MATCH` 移除激活插入的
PATH 段，保留原有的同名条目和之后加入的目录，并恢复 activate 捕获的变量和 PowerShell prompt。
Zsh 在激活前已启用 PATH 自动去重时，`deactivate` 也会恢复 `OSDK_ZSH_PATH_MOVED`
记录的原有目录位置。直接继承这份激活状态的 Bash、Zsh、Fish、PowerShell 同样适用。
如果普通目录的最后一份已经手动删除，停用后它仍保持删除。
Zsh 在激活或继承后才开启去重时，被折叠的原有目录可能无法恢复。见 [activate 的恢复规则](../activate/guide.md)。
单独手动删除无关目录的一个副本时，停用会保留这项编辑。

没有专属配置；与 `activate` 成对使用。

Fish 撤销允许保存变量已清理的状态；重复撤销仍应成功返回。
