# `osdk uninstall`

卸载一个明确的工具版本。

```bash
osdk uninstall <TOOL[@VERSION]> [-g|--global]
```

- 别名：`osdk rm`。
- `--global` 只支持用户全局 npm 动态包，其他 backend 会拒绝。
- 前缀（如 `node@20`）优先匹配名称完全相同的安装，否则按整段匹配选最新的已安装版本；
  `go@1.2` 不会匹配 `1.22.x`。
- 显式 Rust 名称优先卸载同名登记项。例如存在 `v1.98.0` 登记时，
  `osdk uninstall rust@v1.98.0` 会卸载这项登记。
  自定义登记名为 `latest` 时，`where rust@latest` 和 `uninstall rust@latest` 都优先
  指向该登记；没有同名登记时，`where rust@latest` 查看当前选择，
  `uninstall rust@latest` 与裸 `uninstall rust` 则按 `stable` 在已安装登记中定位，
  等价工具链名（如只登记了 `stable-gnu`）也会命中并连同 marker 一起卸载，
  没有匹配时报错而不是报告成功。
- 多个普通 Rust 登记（如 `stable`、`stable-gnu`、完整 host 名）可以指向同一个 rustup
  工具链根；卸载其中一个会删除该物理根，并清理解析到同一根的全部普通登记。链接登记
  （`.osdk-linked`）保持字面身份，不会被连带删除。
- 卸载普通动态工具时，若用户全局配置仍选择被删除的版本，会同步移除该全局 pin 与对应用户 lock 条目；项目配置和项目 lock 不变。
- Android 的共享 SDK root 入口（`platform-tools`、`emulator`）只在指向被卸载版本时移除；仍指向其他已安装版本的入口保留，卸载入口实际指向的版本时清空入口。

```bash
osdk uninstall node@20.11.1
osdk uninstall -g npm:prettier@3
```

`npm:` 工具不带 `-g` 时只删除隔离安装，用户配置、全局锁和全局命令不变。
仅全局副本通过校验时会报错并保留全局安装。隔离副本可能已损坏，不能凭这条提示改用 `--global`。
依次检查点名的项目别名、项目中直接写包名的声明、同包其他项目别名。全局选项不参与筛选。
显式选项覆盖项目选项，同一优先级仍有冲突时会中止卸载。
同版本有多份匹配时会拒绝删除。可写 `osdk uninstall 'npm:prettier[installer=npm]@=3.6.2'`
指定安装器和精确版本，默认安装器设置用 `[installer=auto]`。
从旧版 schema 2 锁安装的隔离副本，仍需安装目录里的 `package-lock.json` 与原始摘要一致。

删除前确认请求解析到了预期身份。脚本核对 Rust 卸载目标时，应在 `where` 和
`uninstall` 中都使用实际工具链名，不要用 `rust@latest` 代替。仍被项目 lock/config
引用的工具以后执行 `install` 可能再次被物化。
