# `osdk env`

打印激活的 shell 在当前目录下会有的环境，供没有 shell 钩子的 IDE、CI、容器和脚本
使用。只读，不安装、不改任何状态，不需要信任。

```bash
osdk env [-f, --format <FORMAT>]
```

| `--format` | 输出 |
| --- | --- |
| `dotenv`（默认） | `KEY=VALUE` 行，值不加引号；含完整 PATH |
| `json` | 单个 JSON 对象，键为变量名；含完整 PATH |
| `bash` / `zsh` | `export KEY='VALUE'`，PATH 写成在 `$PATH` 前追加 |
| `fish` | `set -gx KEY 'VALUE'`，PATH 在 `$PATH` 前追加 |
| `powershell` | `$env:KEY = 'VALUE'`，PATH 在 `$env:PATH` 前追加 |

```bash
osdk env > .env
osdk env --format json
eval "$(osdk env --format bash)"
osdk env --format powershell | Out-String | Invoke-Expression
```

内容与 `hook-env` 是同一份计算：backend 环境（`JAVA_HOME`、`ANDROID_HOME`……）、
下游缓存目录、已启用的模型 adapter，以及 shim 与各工具目录组成的 PATH。

- dotenv / json 以当前继承的 PATH 为基础，撤下外层激活插入的一段，再叠加当前目录的
  工具。其余同名条目和之后加入的目录保持顺序和出现次数。Zsh 在激活或继承后才去重时，
  见 [activate 的恢复限制](../activate/guide.md)。
- dotenv 不加引号是刻意的：`docker --env-file` 把引号当作值的一部分。含换行的值
  无法写成 dotenv，命令报错并提示改用 json。
- shell 格式不带钩子的 `OSDK_ORIG_*` / `OSDK_MANAGED_ENV` 簿记，适合执行一次；不随
  目录切换，不能代替 [`activate`](../activate/guide.md)。
- 输出只描述当前目录；换项目要重新导出。已配置但未安装的工具在 stderr 提示后被跳过，
  其余照常导出，与激活一致。

要直接在这个环境里运行命令，用不带 `--tool` 的 [`exec`](../exec/guide.md)。
