# `osdk trust`

按配置文件规范路径与受管内容摘要记录信任。门是按命令作用域开的：每个命令只会
被它实际能碰到的受管键挡住。

```bash
osdk trust [PATH]
osdk trust list
osdk trust prune [--dry-run]
```

| 形式 | 语义 |
| --- | --- |
| `trust [PATH]` | 信任文件或目录；省略时使用最近项目配置 |
| `trust list` | 列出内容绑定的信任记录 |
| `trust prune --dry-run` | 预览文件已不存在且父目录可读的陈旧记录 |
| `trust prune` | 删除上述陈旧记录 |

作用域：安装类命令看校验设置/`sources`/`registries`、`[tools]` 里打开的 `allow_builds`，以及 `cargo:` 条目（编译必然运行 `build.rs` 与过程宏，改版本需重新信任），`run` 看 `[task]`，
`pkg apply` 只看在本机适用的 `[sys.pkg]` 条目；`models` 不要求信任。受管内容变化后
旧摘要不再授权新内容。不可访问路径不会被 prune，因为它可能只是未挂载磁盘。

`osdk config list` 遇到未知顶层键或配置段时会警告并忽略。先检查拼写，尤其是
`[toolz]` 这类近似名称。需要检查信任的命令仍会要求批准未知键和配置段。
看到 `<redacted>` 时，在配置文件中核对含 `://` 的键，不要将其中的凭据贴进回复。

CLI 与 shim 共用同一份批准。在 macOS 和 Windows 上，新增仅含 Linux 软件包的 `[sys.pkg]` 段后，原有 registry 批准仍可用于启动工具。
