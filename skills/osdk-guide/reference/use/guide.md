# `osdk use`

安装（若缺失）并把一个工具设为当前选择。

```bash
osdk use <TOOL[@VERSION]> [-g|--global] [-o KEY=VALUE]...
```

| 参数 | 语义 |
| --- | --- |
| `<TOOL>` | 单个工具请求 |
| `-g, --global` | 写用户全局选择；npm 动态包使用受控全局 prefix |
| `-o, --opt` | backend 选项，可重复 |

```bash
osdk use node@20
osdk use -g python@3.12
osdk use npm:prettier@3 -o installer=pnpm
```

显式 `TOOL@latest`、前缀或范围先解析当前来源中的匹配版本，再检查该精确目标是否已
安装；已安装则复用并提示已是最新，不把本地最高版本当成远端最新。裸 `TOOL` 可以
复用本地匹配版本。动态工具的精确版本及 `=...` 逐字 pin 保留本地直接复用。
浮动请求离线仅使用缓存或本地 catalog，不能确认远端最新；固定 GitHub
catalog 的权威性不变。更新全局 GitHub 工具：

```bash
osdk use -g github:lejunyang/ai-auto-desktop@latest
```

维护已有全局选择用 `osdk upgrade -g [TOOL...]`：接受工具名、配置别名，或归属唯一的
已安装全局命令（如 `aad`），歧义时要求完整 ID/别名；遵守原版本约束和选项，
更新用户 lock，忽略当前项目。改变约束或 backend 选项仍用 `use -g`。

项目级选择写入最近的 `osdk.toml [tools]`，并把实际安装的精确工具及受管 runtime 依赖
写入同目录的当前平台 `osdk.lock`。配置与 lock 作为一个元数据事务发布：lock 更新失败时
恢复原配置。已有结构化工具若被 `when` 排除在当前平台之外，`use TOOL@VERSION` 只更新其
`version`，保留 `when`、`lazy` 与 backend 选项；不在错误平台安装，也不为该平台写 lock。
此路径不能同时修改 `-o/--opt`，backend 选项需在匹配平台上更新并验证。Node 项目里的
`npm:` 工具还会按项目语义更新最近的 `package.json` 和原生 package-manager lock。全局
`use` 不写项目 lock；依赖原生安装图的全局 npm/Go 工具继续使用用户 lock。相关配置见
`reference/configuration/tools.md`；请求语法见 `reference/tool-requests/guide.md`。

GitHub 工具若已配置 `catalog-url` / `catalog-sha256`，`use` 会继承它们：`latest` 只取
catalog 内的最新版本，改成显式版本也不会查询在线 Releases。要恢复 GitHub 版本发现，
从对应项目或用户配置的工具条目中同时移除这两项，再运行 `use`；清缓存不能解除该限制。

隔离的全局 npm/pnpm 安装会保留 `NODE_EXTRA_CA_CERTS`，并将相对文件路径解析为绝对路径。附加信任根不会关闭 TLS 校验，也不会导入用户 npmrc。其他 TLS 覆盖设置仍受隔离检查约束；registry 探测仍必须通过可信 HTTPS 连接。

全局 `npm:` 工具（npm/pnpm 安装器）匿名安装。用户 npmrc/环境中的认证本身不再阻断公共包，
也不会导入凭据；无需删除用户登录配置。用户 npmrc 里的 registry 保留原地址，公共源和
私有/公司源都一样（不带凭据访问，源要求登录时安装失败并提示）。scope 路由、地址内凭据、
不可读/重定向配置、自定义 TLS/代理策略及受管 Node npmrc 的认证仍拒绝。要给全局安装单独
指定源，在用户配置写 `[registries.npm] default` 并设 `[settings.precedence] npm = "osdk"`。
需要认证的包不受此修复支持；项目 `use`、`exec` 与 shim 继续遵循原生认证配置。

`-o allow_builds=...` 控制全局安装期的依赖脚本：省略或 `false` 禁止；`true` 允许整个依赖图，
按受管安装器的实际主版本兑现（npm 12 起同时传 `--dangerously-allow-all-scripts`，更早的 npm
本就默认执行、只去掉 `--ignore-scripts`）；npm 下的包名 allowlist 会在安装前报错，需要
包级放行时改用 pnpm。主版本读不出来时 `true` 在安装前报错，不会发出无法兑现的放行。

受控全局安装完成后会只读诊断被拦的脚本类别与异常 bin 产物，提示使用 osdk 的
`-o allow_builds=...`。成功提示中的产物路径指向最终安装根；失败时先检查仍可读的
暂存产物，再按原流程清理并返回原安装错误。相同安装观察不重复提示。

npm shim 的全局安装来源与当前安装文件绑定，供 `doctor` 复用；旧记录失效时按原安装来源重新核实许可。详见 npm 指南的全局安装脚本诊断。
