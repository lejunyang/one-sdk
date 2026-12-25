# `osdk which`

查询当前目录所选的真实命令入口，而不执行目标程序。

```bash
osdk which <COMMAND> [--json]
osdk which node
osdk which prettier --json
```

默认输出可执行文件路径；`--json` 输出同一解析结果的 schema 1，包括
`executable`、`real_executable`、`argv_prefix`、`bin_dirs`、
`install_roots`、`runtime_env`、`launcher_overrides` 和 `override_insert_at`。
系统候选可能标记 `requires_verification`。不安装、不启动版本探针；找不到命令返回非零。
安装路径不是沙箱授权。`where` 查工具安装根目录，`which` 查具体命令入口。
