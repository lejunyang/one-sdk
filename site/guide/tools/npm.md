# npm 开发工具

配置参考：[适用的 tool_order 来源](../config/tool-selection#tool-order-reference)、[项目来源诊断](../config/tool-selection#inspect-sources)、[本工具的选择器、托管变量与缓存覆盖](../config/tool-environment#per-tool-environment)。

osdk 通过 `npm:<package>` 命名空间使用 npm Registry 中发布的命令行包。
`osdk use` 会识别上下文：它可以把工具加入真实 Node 项目、安装为用户级全局工具，
也可以在没有 Node 项目时保留原有的 osdk 隔离安装。

::: tip 先区分两个名字
`npm@11.5.2` 安装的是 npm 包管理器；`npm:prettier@3` 选择的是 npm Registry 中的
Prettier 包。若要选择 Registry 中名字就叫 `npm` 的包，请写 `npm:npm`。
:::

升级已有全局包用 `osdk upgrade -g npm:prettier`；省略包名的 `osdk upgrade -g` 升级
全部适用全局选择。它遵守用户原版本约束与安装器选项，保留 `when`、`lazy`，并更新用户
lock；改变约束用 `osdk use -g npm:prettier@latest`。当前项目不参与这条全局升级路径。
已安装全局包的命令归属唯一时，也可写 `osdk upgrade -g prettier`；存在多个拥有者时
必须改用完整工具 ID 或配置别名，项目安装和外部 PATH 命令不会成为全局升级目标。


## `use` 如何选择作用域

| 命令与上下文 | 安装目标 | 配置与 lock |
| --- | --- | --- |
| 在 `package.json` 下执行 `osdk use npm:prettier@3` | 最近的真实 Node 项目 | `osdk.toml`、`osdk.lock`、原生 package lock，以及本地筛选命令 generation |
| `osdk use --global npm:prettier@3` | osdk 控制的全局前缀 | 用户 `config.toml` 和用户 `osdk.lock`；忽略当前项目 |
| 祖先目录中没有 `package.json` 时执行本地 `use` | 原有 osdk 隔离安装 | 普通项目 pin，以及 osdk 自有合成项目和 shim |

最近的普通 `package.json` 是硬项目边界。较近 manifest 是软链接或格式异常时，osdk
不会跳过它并落到外层项目。显式 `osdk install npm:...` 与
`osdk exec --tool npm:...` 继续使用隔离的受管工具流程；修改真实项目只发生在本地
`use`。

## 将工具加入 Node 项目

可在项目根目录下的任意子目录执行 `use`，然后启用 Shell 激活：

```bash
cd my-app/packages/web/src
osdk use npm:prettier@3
eval "$(osdk activate bash)"
prettier --check .
```

osdk 会先解析并安装受管 Node，再把 Prettier 加入最近的项目。如果包已经位于
`dependencies`、`devDependencies`、`optionalDependencies` 或 `peerDependencies`，它会
留在原区段；新包默认加入 `devDependencies`。若一个包同时是 peer dependency 和开发
依赖，这两个角色都会保留。项目添加始终禁用 lifecycle scripts。

安装器返回后，osdk 会校验已安装包的名称与精确版本、包声明的 `bin` 目标，以及
`node_modules/.bin` 中对应的 launcher。没有可执行命令、包身份不符或路径逃出包目录时
都会 fail closed。

随后，osdk 只把已配置包声明并通过校验的命令发布到不可变的自有 generation：

```text
.osdk/npm-bin/generations/<sha256>/bin/
```

其中的 launcher 仍执行 `node_modules/<package>` 下包实际声明的目标；包管理器生成的完整
`node_modules/.bin` 只用于安装后校验，osdk 从不把它加入 PATH。继续配置 npm 工具时，
新 generation 只保留配置 spec 仍与项目完全匹配的选择；命令名冲突会 fail closed。

该操作还会写入或更新类似下面的结构化项目选择：

```toml
[tools]
node = "22.17.0"
"npm:prettier" = { version = "3", installer = "npm" }
```

精确受管 Node 版本与具体安装器会一起记录；已有 Node 工具项的其他选项会保留。声明 npm
工具本身不需要信任（安装默认传 `--ignore-scripts`），因此之后编辑 `[tools]`、新增包或
调整版本都不会要求重新 `osdk trust`；只有写入受管键才会。详见
[项目配置信任](../config/trust#哪些键需要信任)。

## 安装器选择

修改项目之前，osdk 会读取最近的 `package.json` 及其同目录下可识别的原生 lock。
自动选择会按固定顺序参考三个信号，并在第一个给出答案的地方停止：

1. `package.json#packageManager`，其次 `devEngines.packageManager`，即项目自己声明的
   归属安装器。
2. 拥有现有可识别 lock 的安装器，这样项目会继续沿用已经写过 lockfile 的管理器。
3. 配置的默认值，只有在项目没有任何声明时才会用到。

目前可识别的 lock 格式是 npm `package-lock.json` / `npm-shrinkwrap.json` v2 或 v3，以及
pnpm v9。声明必须与唯一现有的原生 lock 一致；同时存在两个或更多可识别 lockfile 时，会在
修改任何内容前因歧义而拒绝。自动模式只接受声明的 npm 或 pnpm；其他管理器需要
先明确选择支持的安装器。

第 3 步中的兜底默认值开箱为 npm，并且可以配置：

```toml
# config.toml
[settings.npm]
default-installer = "npm"   # 或 "pnpm"
```

`OSDK_NPM_DEFAULT_INSTALLER` 可以为单次调用覆盖它。由于它只在最后才被参考，修改这个值
不会把已经声明安装器、或已经拥有 lockfile 的项目切换到别的安装器。

需要时可显式选择安装器：

```bash
osdk use npm:prettier@3 -o installer=npm
osdk use npm:prettier@3 -o installer=pnpm
```

显式选择可以覆盖 package-manager 声明，但仍须与当前 lock 兼容：npm 与 pnpm 不会覆盖
对方的 lock。安装器在修改项目前就已确定，且最多只执行一次；npm/pnpm 失败会直接返回，
osdk 不会换一个安装器重放操作。

## 项目激活与信任边界

项目配置含 npm 工具且已经信任时，Shell hook 只会把当前筛选后的
`.osdk/npm-bin/generations/<sha256>/bin` 加到 PATH 前面，绝不会加入项目原始的
`node_modules/.bin`。激活过程只读，且必须同时通过以下检查：

- 已信任的 `osdk.toml` 与最近的普通 `package.json` 属于同一项目根；
- `.osdk/npm-bin/current` 是普通且有效的 JSON 指针，其 generation schema、平台、内容
  派生 ID 与 manifest 一致；
- 所有 `.osdk/npm-bin` 自有目录都是项目内的非软链接目录，generation 只含声明的文件；
- 每个已发布包及其 spec 仍匹配已信任项目配置，且安装名称、精确版本、声明目标和筛选
  launcher 都重新通过校验；
- 筛选后的 generation 不提供 `node`，避免替换当前选中的受管运行时。

指针、generation 或任一目标缺失、过期、被修改或不安全时，hook 会忽略整个筛选目录。
校验通过时，筛选命令位于 osdk shim 与受管运行时路径之前。成功的 `use` 会发布
generation（新内容先通过 staging 构建），并原子替换 `current` 指针；较旧的完整
generation 可能作为可丢弃的本地状态保留。

建议在该 package 根目录的忽略文件中加入精确规则：

```text
/.osdk/npm-bin/
```

若要在仓库根统一覆盖嵌套 workspace package，请使用 `**/.osdk/npm-bin/`。不要直接忽略
整个 `.osdk/`，以便将来仍可有意提交该目录下的其他项目 metadata。

## 安装全局 npm 工具

全局作用域忽略当前项目的 manifest、声明和 lock，也包括项目的 Node pin：全局工具在任何目录下
都使用安装它时的 Node（用户全局的 `node` pin，或已安装的最新 Node）：

```bash
# 使用配置的默认安装器，开箱即为 npm。
osdk use --global npm:prettier@3

# 显式使用受管原生包管理器。
osdk use -g npm:eslint@9 -o installer=npm
osdk use -g 'npm:@antfu/ni@0.21.12' -o installer=pnpm
osdk where --global 'npm:@antfu/ni'
osdk uninstall --global 'npm:@antfu/ni@0.21.12'
```

osdk 会安装所选 Node 与所需的包管理器。随后每个安装器都会在 osdk 控制的
前缀中执行自己真正的 global-add：npm 使用 `install --global --prefix ...`，pnpm 使用
`add --global`。osdk 会适配生成的原生全局布局，校验选中包及其声明命令，并只通过 shim
发布这些命令。两种模式都不会修改环境中的 Node 安装或当前项目。

所选版本和安装器写入用户配置；基本的 package、scope、Node、installer 和可选原生
lock 身份写入 `$OSDK_CONFIG_DIR/osdk.lock`。npm 全局安装不会生成依赖 lock，因此不会为它
记录原生 lock 身份；pnpm 的 `pnpm-lock.yaml` 保留在其受控安装目录中。

`where --global` 只在全局 npm 安装中解析，并忽略项目选择。
`uninstall --global` 会删除规范全局根和任何明确标记为 global 的旧版根，然后清理匹配的
用户配置、用户 lock 条目，以及不再由其他已安装工具拥有的 shim。安装删除与这些元数据
变更会串行执行，并在失败时一起回滚。

## 直接运行 `npm i -g` / `pnpm add -g` 也受纳管

即使不经过 `osdk use --global`，而是通过 osdk shim 执行托管包管理器自带的全局安装命令，osdk 也会把它们重定向到受控目录（npm 的 `npm_config_prefix` 指向 `data/global/npm`、pnpm 的 `PNPM_HOME` 指向 `data/global/pnpm`），并在**命令退出后自动对账**：新装的命令立即得到 shim、卸载的命令自动清理，不需要再手动 `osdk reshim`。

```bash
npm i -g @anthropic-ai/claude-code
pnpm add -g cowsay
# 退出即生效，直接输入命令名即可
```

统一的全局安装纳管（含 Yarn、Bun、Deno，以及 Go/Cargo 这类自包含原生工具）见
[JavaScript 包管理器 → 全局安装自动纳管](./package-managers#全局安装自动纳管)；其中区分存储保留、项目外运行时选择、native addon 重建、系统管理器与原生输出覆盖。

托管 npm 自身也持久设置共享 prefix 默认值，因此直接调用原始 npm、没有 shell
激活时仍默认写入 `data/global/npm`。升级后用 `osdk reshim` 补齐已有安装；不会
移动旧包。用户 npm 配置及显式 prefix 仍可覆盖原生默认值。直接调用不会触发
shim 的退出后对账，安装完成后运行 `osdk reshim` 发布入口。

旧全局包若仍留在 Node 版本目录，用 `osdk doctor` 检查重复安装，再按
[Node 迁移流程](../runtimes/node#将旧-node-全局包迁往共享目录)预览并执行
`node migrate-packages --from VERSION --to-global`。用 `--keep-shared --package NAME`
保留共享版本并清理旧副本，用 `--package NAME` 显式选择源版本替换共享包。

### 全局安装脚本被拦时

经 npm shim 安装时，用户 npmrc 的 `global=true` 与显式 `-g` 一样触发全局诊断和来源记录。命令行优先于环境、用户、全局和 builtin 配置；`--no-global` 覆盖配置中的全局模式，包仍安装到项目本地目录。

npm 12 起全局安装默认不执行包声明的 `preinstall`、`install`、`postinstall`；pnpm 10 起
默认不执行未批准的构建脚本。包本身会装好、命令退出码仍可能是 0，但脚本本该生成的文件
（原生二进制、补全脚本等）可能缺失。经 osdk shim 执行的全局安装或更新结束后，osdk 会
只读检查本次涉及的包，指出哪个包声明了哪几类脚本、当前真正生效的策略为什么没放行、
该策略来自哪个配置文件，以及按本次实际 npm/pnpm 版本可用的放行办法。

同一包的版本、脚本策略和命令目标都未变化时，重复操作不会再次提示。卸载包 A 后，仍保留
包 B 的诊断记录；随后对未变化的 B 执行 `npm rebuild -g B` 也保持安静。

它不会修改 `.npmrc`、不会自动放行或运行任何包脚本，也不改变命令的真实退出码。声明了脚本
不等于安装失败：策略与实际产物分开报告，只有目标文件确实缺失或明显异常时才提示产物问题；
脚本是否真的执行过通常无法从磁盘确定，osdk 不会据此断言安装失败。

npm 12 的放行按包进行。`-g` 只读取 CLI/环境、用户、全局与 builtin 配置，项目的 `.npmrc`
和 `package.json#allowScripts` 不参与，`npm approve-scripts` 是项目级命令，同样不适用：

```bash
# 允许脚本并在同一次全局安装中重装该包
npm install -g --allow-scripts=@scope/native-tool @scope/native-tool
# 为当前用户持久放行
npm config set allow-scripts=@scope/native-tool --location=user
```

条目与已核实的解析来源比较，不按包自报的名字。npm 12 的全局安装不保存锁文件；经 osdk shim 安装时，osdk 核对本地归档或 npm 缓存中的解析 metadata 与归档，并记录来源供 `doctor` 复用。安装或目标文件发生变化后，旧来源失效。registry 包
写包名、`包名@*`、精确版本，或用 `||` 连接多个精确版本（npm 忽略 semver 范围和 dist-tag）；
本地 tarball 或目录写它记录的 `file:` 路径；别名安装按真实包名放行，写别名不生效。
`ignore-scripts=true` 优先于 allowlist。上面这条命令会同时重装该包；包若来自本地路径、链接
或别名，请在原安装命令上加上对应的 `--allow-scripts=<来源>` 后重装，不要换成 registry 包。
来源未知时，先从原安装命令、可用的原生锁或 prefix 下的 `.osdk-script-sources.json` 核实许可身份，再沿用原命令加上许可参数后重装。

pnpm 10/11 使用自己的全局策略：

```bash
pnpm add -g --allow-build=@scope/native-tool @scope/native-tool
# 或在该版本的全局配置中批准构建
```

pnpm 11 的持久许可来自 `<PNPM_HOME>/global/v11/pnpm-workspace.yaml` 中的
`allowBuilds`（例如 `allowBuilds: {"@scope/native-tool": true}`）。显式拒绝项设为
`false`；CLI `--allow-build` 可以覆盖同名项，`--ignore-scripts` 仍优先。osdk 的安装后提示
和 `doctor` 读取这份全局文件，不把调用项目的 workspace 或 XDG `config.yaml` 中的
`allowBuilds` 当成全局许可。文件或规则读不清时会指出具体位置。pnpm 为同一全局
安装组创建的目录别名只报告一次。

pnpm 11 安装本地压缩包时，只放行包名不会执行脚本。先核对压缩包，再从全局安装组的
`pnpm-lock.yaml` 查到完整依赖标识，在原命令上加入对应参数，例如
`--allow-build=tool@file:../tool.tgz`。链接和别名也要保留原安装来源。

npm 11 及更早版本默认执行安装脚本，也不读取 `allow-scripts`，因此不会出现这类提示。
`osdk doctor` 用同一套检查报告已安装的全局包（包括 osdk 自己安装的 `npm:` 工具），
可以在事后排查。`osdk use -g` 的隔离安装默认禁止脚本，也不会读取用户 npmrc；需要放行时
使用 `-o allow_builds=true`（见下文「构建脚本策略」）。

受控 `osdk use -g npm:PKG` 和 `osdk upgrade -g npm:PKG` 安装完成后也会给出同一套
脚本与产物提示，修复办法使用 osdk 的 `-o allow_builds=...`。成功发布后，提示中的文件路径
指向最终安装目录。安装失败时，清理暂存目录前先检查仍可读的包和文件，保留原安装错误与
清理行为。同一安装的策略与产物观察没有变化时不重复提示。

## 包名与版本语法

```text
npm:<package>[@VERSION]
npm:@<scope>/<package>[@VERSION]
```

普通包与 scoped 包都受支持：

```bash
osdk use npm:prettier@3
osdk install 'npm:@antfu/ni@0.21.12'
osdk exec -t 'npm:@antfu/ni@0.21.12' -- ni
```

scoped 包中的第一个 `@` 属于 scope，最后一个 `@` 才分隔版本。Shell 通常不会特殊
处理它，但单引号可以避免命令被其他包装层误解。省略版本会选择最新稳定版；`3`、
`3.6` 等前缀会选择最高的匹配稳定版。

## 其他生命周期命令

```bash
# 隔离安装或单次执行；两者都不修改 package.json。
osdk install npm:prettier@3
osdk exec --tool npm:prettier@3 -- prettier --check .

# 查看当前选择和 osdk 自有的隔离/全局安装。
osdk current npm:prettier
osdk list npm:prettier
osdk where npm:prettier@3.6.2

# 默认 lifecycle 保持项目/隔离语义；全局操作必须显式选择。
osdk --yes uninstall npm:prettier@3.6.2
osdk where --global npm:prettier@3.6.2
osdk --yes uninstall --global npm:prettier@3.6.2
osdk reshim
```

普通 `where` 按配置的作用域查找，没有指定作用域时优先找隔离安装。
普通 `uninstall` 只删除隔离副本，全局安装器设置不参与选择。
如果只有全局副本通过校验，osdk 会说明全局安装未改动。隔离副本的锁文件损坏时也可能看到这条提示。
`--global` 会将卸载目标改为全局安装。

卸载时，点名的项目别名优先，其次是项目中直接按包名写的声明，最后才看同包的其他项目别名。
命令行选项会覆盖声明里的同名选项。全局别名可以用来指明包名，但不提供隔离副本的筛选条件。
同一优先级的声明仍有冲突时，osdk 会报错并保留所有副本。

没有项目声明和显式选项时，osdk 会检查指定版本的所有有效隔离副本。
如果仍有多份匹配，命令会报错并全部保留。例如，用
`osdk uninstall 'npm:prettier[installer=npm]@=3.6.2'` 删除记录了 npm 安装器的副本，
用 `[installer=auto]` 选择使用默认安装器设置的副本。

`--global` 只操作匹配的全局副本。加入真实项目的包仍由项目及其包管理器所有。激活命令来自筛选 generation，其中的 launcher
指向 `node_modules/<package>` 下已配置包通过校验的声明文件。
`osdk list-remote npm:prettier [FILTER]` 可列出 Registry 中的稳定版本。

## 构建脚本策略

本地项目 `use` 始终禁用 lifecycle scripts，无论使用原生 npm 还是 pnpm。隔离与
全局安装也默认禁用脚本；已经审阅的包可通过结构化工具项或单次选项放行：

```toml
[tools."npm:@scope/native-tool"]
version = "1.2.3"
installer = "pnpm"
allow_builds = ["@scope/native-tool", "esbuild"]
```

| 配置 | 对隔离/全局安装的效果 |
| --- | --- |
| 省略或 `false` | 禁止所有依赖的构建脚本 |
| `["pkg-a", "pkg-b"]` | 所选安装器支持 allowlist 时，只允许列出的包 |
| `true` | 允许整个依赖图执行脚本；只应在完整审阅后使用 |

单次形式是 `-o allow_builds=esbuild,sharp`。当前 osdk 的 npm 安装适配器不支持
`allow_builds` 的包名列表；npm 12 的原生命令支持按包放行（`--allow-scripts`），但 osdk 的
受管安装尚未接入。因此在 npm 下按包 allowlist 会在安装前直接报错，而不会静默放行整个
依赖图。需要在 osdk 管理的 npm 安装中放行脚本请使用 `true`；确实需要包级列表时请选择 pnpm。

`true` 按受管安装器的实际主版本兑现。npm 12 起安装脚本默认被拦，osdk 会同时传入
`--dangerously-allow-all-scripts`；npm 12 以前脚本本就默认执行，只去掉
`--ignore-scripts`。受管 npm 的主版本读不出来时，`true` 在安装前报错。

## 选项变更与重新安装

对 osdk 自有的隔离与全局安装，`installer` 和 `allow_builds` 是安装身份中的 material
options，而不是版本匹配后可以忽略的提示。`.osdk-install.json` schema 1 保存嵌套的
`identity` 对象，其中包含 `tool`、`version`、`platform`、`scope`、`material_options`、
`dependencies`、`materials` 与 `install_id`；`install_id` 是该规范身份的 `b3-v2:` 摘要。

物理安装根包含该指纹，因此同一 scope 内同一 npm 包精确版本的多个身份可以共存。复用、
activation、shim 分发、`where`、`uninstall` 与 `reshim` 都从活动请求派生同一精确身份，只
选择对应根；绝不会仅因版本相同而回退到其他身份。

旧 `.osdk-tool.json` 只会被扫描以识别和报告遗留安装。无论旧 inventory 的 schema 是 1
还是 2，都不能授权复用或执行；动态 inventory 不存在 schema 1/2 兼容路径。请重新安装以
创建 `.osdk-install.json` schema 1。离线重装仍需满足所选安装器要求的原生 lock 或 graph，
以及已预热的 cache/store。不要手工编辑这些身份文件。项目管理的 npm 包继续由真实项目和
其 `.osdk/npm-bin` 筛选 generation 所有，不属于这些指纹化安装根。

## Source 与共享存储

`osdk install npm:<包名>`、`osdk exec --tool npm:<包名>` 与合成项目的 `osdk lock`
都会使用用户 npmrc 声明的 `registry`。版本查询、生成依赖图及未锁定安装只访问
该源，仍使用空的用户和全局 npm 配置。源不可匿名访问时，添加 `[sources]`
自定义源后用 `--source <id>` 显式选择。未配置 npmrc registry 时，版本 metadata
仍用常规 npm source 选择，包括 npmmirror 和 npmjs。
它与受管原生 npm 或 pnpm 进程启动前执行的 `[registries.npm]` 预检不同。项目委托保留
文档约定的显式 Registry 优先级；全局委托在 osdk 控制的前缀中匿名安装。
用户 npmrc 或环境变量中仅存在认证信息（例如 npmjs 登录 token）不会阻止安装公共包，
无需删除登录配置。凭据不会复制到隔离配置、传给安装器或发送给镜像；需要认证的包仍不支持。
显式声明的原生 Registry 保持原地址，不因忽略认证而切换到镜像：已知公共源如此，
私有或公司内网源也一样（不带凭据访问；源要求登录时安装失败，并提示改用哪个源）。
scope 路由、地址里带凭据、不可读配置、自定义配置位置、TLS 或原生代理策略仍会拒绝；
受管 Node 内的 npmrc 认证也保持拒绝，因为不能保证属于被隔离的用户配置层。
要给全局安装单独指定源，在用户配置里写 `[registries.npm] default` 并设
`[settings.precedence] npm = "osdk"`，此时不再读用户 npmrc 的 `registry`。
该作用域使用可匿名访问的 Registry；`exec`、shim 和项目委托继续保留原生认证语义。

未锁定的隔离安装会为每个排序 source 重建干净的 synthetic project；`osdk lock` 生成
依赖图时也逐 source 重建 manifest 和 `.npmrc`，并在每次尝试前删除旧
`package-lock.json`。graph-only 阶段固定 `--package-lock-only --ignore-scripts`，因此这类
回退不会重复执行 lifecycle script。已有原生 lock 的重放仍只执行一次。

所有 npm 驱动的工具会跨项目、全局作用域、包和版本共享以下 osdk 自有路径：

```text
$OSDK_CACHE_DIR/npm/v1/cache
$OSDK_STORE_DIR/npm
```

共享布局避免重复下载相同包内容，而每个真实项目或受控全局安装仍保留自己的原生
lock。

## `osdk.lock` 提供什么保证

项目感知的 `use` 会在当前 lock schema 4 `osdk.lock` 中写入紧凑的 npm metadata 条目，
包括 package、解析版本、
具体 installer、scope、精确 Node 版本、公开选项，以及原生 lock 的 kind、format 与
SHA-256。全局工具的用户 lock 使用相同的 metadata-only 模式；npm 全局安装没有原生
lock 身份。

::: warning 依赖图限制
`osdk.lock` 中的 metadata 本身**不会**捕获或重建 npm 传递依赖图。安装器的原生 lock
仍是依赖图来源：真实项目中的 `package-lock.json`、`npm-shrinkwrap.json` 或
`pnpm-lock.yaml`，或者受控全局安装目录中保留的 pnpm lock。npm 全局安装没有依赖 lock，因此只凭用户 `osdk.lock` 无法复现其传递依赖选择。
:::

项目工作流应同时提交 `package.json`、原生项目 lock、`osdk.toml` 与 `osdk.lock`。旧 lock
schema 2 graph sidecar 仍可兼容读取，但当前 lock schema 4 不再创建新 sidecar，也不嵌入
它的 payload。

对于用 schema 2 锁文件装好的隔离副本，`list`、`where` 和 `uninstall` 会核对安装目录中
`package-lock.json` 的原始摘要。文件缺失或内容变化时，这些命令会排除该副本。

这里的 lock schema 与 `.osdk-install.json` schema 1 相互独立：安装身份决定本地存储与
lifecycle 操作，`osdk.lock` schema 4 保存与 schema 3 兼容的 npm 选项与重放 metadata；
`.osdk-tool.json` 只用于
遗留状态识别。

安装器规划、metadata 校验、原生前缀隔离和激活安全检查见
[npm 工具实现](../../internals/npm-tools)。

隔离的全局 npm/pnpm 安装会保留 `NODE_EXTRA_CA_CERTS`，并将相对文件路径解析为绝对路径。附加信任根不会关闭 TLS 校验，也不会导入用户 npmrc。其他 TLS 覆盖设置仍受隔离检查约束；registry 探测仍必须通过可信 HTTPS 连接。

项目隔离的原生 npm 安装同样保留 NODE_EXTRA_CA_CERTS，并在切换到临时项目目录之前解析其文件路径。
合成项目只读取用户默认 `registry`，包括 `NPM_CONFIG_PREFIX`、`npm_config_prefix`
或 `PREFIX` 下的 `etc/npmrc`；显式 `GLOBALCONFIG` 优先于 prefix 查找。
只有 scope、proxy、cafile、strict-ssl 或相应环境设置
不会阻断安装，仍沿用原来的工具源。npm 脚本和 `osdk exec npm` 导出的 registry 不被当作
新的用户配置。`[settings.precedence] npm="osdk"` 配合 `[registries.npm] default` 可覆盖
原生默认源；离线跳过原生源预检。无法匿名使用的显式默认源会报错并给出 osdk 配置出口。
`osdk source pin npm:<包名> <id>` 或 `--source <id>` 的显式内置/自定义源优先于原生配置，
只使用该源。`source list` 始终展示可管理的 osdk 源，取消 pin 恢复原生选择。
切换到固定源失败时，保留原来的安装。

`osdk exec --tool npm:... -- <命令>` 按所选安装清单中的公开命令名解析目标，
即使实际文件名不同（例如 `prettier.cjs`）也能执行。显式可执行文件路径保持不变。
