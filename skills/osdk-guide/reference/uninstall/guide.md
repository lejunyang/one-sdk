# `osdk uninstall`

卸载一个明确的工具版本。

```bash
osdk uninstall <TOOL[@VERSION]> [-g|--global]
```

- 别名：`osdk rm`。
- `--global` 只支持用户全局 npm 动态包，其他 backend 会拒绝。
- 前缀（如 `node@20`）优先匹配名称完全相同的安装，否则按整段匹配选最新的已安装版本；
  `go@1.2` 不会匹配 `1.22.x`。
- 卸载普通动态工具时，若用户全局配置仍选择被删除的版本，会同步移除该全局 pin 与对应用户 lock 条目；项目配置和项目 lock 不变。
- Android 的共享 SDK root 入口（`platform-tools`、`emulator`）只在指向被卸载版本时移除；仍指向其他已安装版本的入口保留，卸载入口实际指向的版本时清空入口。

```bash
osdk uninstall node@20.11.1
osdk uninstall -g npm:prettier@3
```

删除前确认请求解析到了预期身份。仍被项目 lock/config 引用的工具以后执行 `install`
可能再次被物化。
