# 应用依赖

`osdk install` 装的是**工具**：把 Node、pnpm、Python 放进 osdk 自己的隔离目录。
`osdk deps` 装的是**项目自己的依赖清单**：读 `package.json`，驱动项目自己的包管理器，
把整份依赖闭包装进项目。

两者职责不重叠：

| 你想做的事 | 用哪个 |
| --- | --- |
| 准备 pnpm 本身 | `osdk install pnpm` 或 `[tools]` |
| 把整份 `package.json` 兑现成 `node_modules` | `osdk deps` |
| 增加或删除单个依赖 | `osdk install npm:<包名>` |

## 启用

`deps` 不会因为目录里有 `package.json` 就自动动手——那属于「隐式的大副作用」，
和 `osdk install` 不会顺手去拉模型是同一个判断。你需要显式声明一个 provider：

```toml
# osdk.toml
[deps.pnpm]
```

一行就够了。声明之后有两种用法。

**显式调用：**

```bash
osdk deps --list            # 探测到的 provider 与新鲜度
osdk deps --dry-run         # 打印将执行的命令，不执行
osdk deps                   # 兑现整份清单
osdk deps --explain         # 附带说明每个新鲜度判定的理由
```

**自动兑现（默认开启）：** 裸跑 `osdk install`、`osdk run <任务>`、`osdk exec`
之前，osdk 会先看声明的依赖是否还新鲜，过期才兑现。所以 clone 一个项目之后
直接 `osdk run dev`，依赖已经就位。

自动检查比对清单哈希，命中时跳过安装。osdk 会查询 Cargo 确定工作区归属，
包括仍留有本地锁的成员。需要扫描已装文件时，显式运行 `osdk deps --verify`。

三种情况不会自动触发：

```bash
osdk install node@22        # 带具体工具时只装那个工具，不碰项目依赖
osdk run build --no-deps    # 单次跳过，install / exec 同样支持
osdk run build --dry-run    # --dry-run 本就不该有副作用
```

要对某个 provider 永久关闭：

```toml
[deps.pnpm]
auto = false                # 只影响自动触发；显式 `osdk deps` 照旧兑现它
```

没有 `[deps]` 段时，`osdk deps` 只列清单和候选项，不安装依赖。
例如 `package.json` 声明了 `"packageManager": "pnpm@10.1.2"`，且没有冲突的锁文件，输出如下。

```
no `[deps]` section; found manifests osdk could manage:
  /path/to/project/package.json
    candidates: bun, npm, pnpm, yarn
    enable in osdk.toml: [deps.pnpm]
```

只在能确定唯一提供者时才给配置建议。Node 项目可凭精确版本声明或唯一的原生锁文件确认归属。
声明无效、归属不明或锁文件冲突时，命令提示核对清单和锁文件，仍成功退出。
被 `deps.disable` 禁用的提供者仍在候选列表中，报告不会建议启用它。
同一目录有 `pyproject.toml` 和 `requirements.txt` 时，两份清单都会列出。
有 `uv.lock` 时只建议 `[deps.uv]`，无锁时请自行选择。
建议适用于所列清单的目录。若在上层配置启用子项目，请把子目录列入 `[deps].roots`。
启用提供者后，用 `osdk deps --dry-run --explain` 检查实际计划。

## 支持的 provider

| provider | 生态 | 清单 | 原生 lock |
| --- | --- | --- | --- |
| `npm` / `pnpm` / `yarn` / `bun` | Node | `package.json` | 各自的 lockfile |
| `uv` | Python | `pyproject.toml` | `uv.lock` |
| `pip-requirements` | Python | `requirements.txt` | 无（普通 requirements 不是完整依赖 lock） |
| `go` | Go | `go.mod` | `go.sum` |
| `cargo` | Rust | `Cargo.toml` | `Cargo.lock` |
| `deno` | Deno | `deno.json` / `deno.jsonc` | `deno.lock` |

### go / cargo / deno 的两点不同

**它们取依赖时不执行依赖的代码。** 实测 `cargo fetch` 不创建 `target/`（说明
`build.rs` 没跑）、`go mod download` 在项目里不留任何产物、`deno install` 不建
`node_modules`。所以这三个 provider 不需要也没有 `--ignore-scripts` 之类的开关——
构建脚本要到真正 `cargo build` 时才是问题。

**冻结模式都是真的，而且 cargo 最严。** `cargo fetch --locked` 在缺 lock 与
**lock 过期**时都会失败；相比之下 `uv sync --frozen` 只保证不改 lock，过期时会按旧
lock 静默装。所以「`--locked` 一词在各生态含义相同」是不成立的假设。

只声明一个 Cargo 成员时，可以在 `[deps]` 里设 `roots = ["crates/demo"]`，启用
`[deps.cargo]`，再运行：

```bash
osdk deps //crates/demo:cargo --frozen --no-install-tools
```

osdk 用已安装或已链接的 Cargo 确认成员归属，在成员目录运行
`cargo fetch --locked`。`--dry-run` 会展示同一计划。Cargo 默认使用工作区根的
`Cargo.lock`，1.97 起可用 `resolver.lockfile-path` 或 `CARGO_RESOLVER_LOCKFILE_PATH`
指定另一份锁。若将 `CARGO_HOME` 设为空，Cargo 从当前用户目录的 `.cargo` 读取配置，
也会使用 `[deps.cargo.env]` 指定的 `HOME`（Windows 上是 `USERPROFILE`）。
成员目录残留的本地锁不会参与归属。被排除的 crate 可以使用自己的锁，
未列入工作区的 crate 由 Cargo 拒绝。锁路径已确定而文件缺失时，osdk 会拒绝冻结计划。
锁路径还未确定时，`--dry-run` 仍可显示 `cargo fetch --locked`。实际拉取由 Cargo 检查
锁是否存在、是否过期，并保留原锁。存在工作区外的路径依赖时，osdk 也会执行锁定拉取。
用 `--list --all --explain` 可查看工作区根和已确认的锁路径。

尚未安装 Rust 时，本地 `Cargo.lock` 可以用于暂定预览。实际调用若允许安装工具，
osdk 会先准备 Rust，再用该工具链的 Cargo 确定生效的锁。
链接的 Rust 若通过共享的 rustup 代理提供 Cargo，实跑会用 osdk 选中的工具链执行
冻结拉取。rustup 可以不设默认工具链。
独立 crate 已有本地锁时，即使 osdk 无法确定实际锁路径，普通 `deps` 也会保留
`--locked`，由 Cargo 校验。

::: tip go 的工具链被钉住
`GOTOOLCHAIN` 默认是 `auto`——`go.mod` 要求更新的 Go 时，go 会**自己下载**另一个
工具链（实测会打印 `go: downloading go1.99.0`）。那样跑起来的就不是 osdk 选定并校验过
的 Go 了，所以 osdk 显式传 `GOTOOLCHAIN=local`。要用更新的 Go，请用
`osdk install go@<版本>`。
:::

### 暂不支持：bundler / composer

osdk 目前没有 ruby / php 的工具后端，也就装不了 bundler / composer 本身。把这两个
provider 列进来，结果会是「声明了、探测到了、然后在装工具那一步失败」——比明确说不支持
更糟。要支持需要先给 osdk 加对应的语言后端。

### Python 的两点差异

**`uv` 用 `--locked` 而不只是 `--frozen`。** uv 的 `--frozen` 只保证「不更新
lock」，**不**校验 lock 与 `pyproject.toml` 是否一致——实测：lock 过期时它 exit=0
并按旧 lock 装，新加的依赖根本没装上。要「lock 必须当令」得用 `--locked`，所以 osdk
使用 `--locked`。这与 `npm ci` 不同（后者在不一致时会失败）。

**`requirements.txt` 是解析输入，不是完整依赖 lock。** 即使每一行都写成 `==`，
它通常仍只列顶层包；`uv pip sync` 会把文件当成环境的完整集合，只安装显式条目并卸载
未列出的传递依赖。osdk 因此使用 `uv pip install -r requirements.txt`：解析并安装完整
传递闭包，但不清理文件之外的包，也不允许 `--frozen` 把顶层版本钉死误报成完整锁。
需要严格可复现的 Python 环境时，改用 `[deps.uv]` 和 `uv.lock`。

依赖装进项目自己的 `.venv`，与「应用依赖在项目内、工具在隔离目录」的分层一致。
osdk 还会传 `UV_PYTHON_DOWNLOADS=never`，确保用的是 osdk 选定的解释器，
而不是 uv 自己悄悄下载的另一个。

原生启动器按宿主平台选择：Unix 使用无扩展名启动器，Windows 可以使用 `.exe`、`.cmd` 或 `.bat`。Unix 不会误选安装包附带的 Windows 启动器。

## installer 如何选定

优先级从高到低，越靠上的越不会被下层覆盖：

1. `package.json` 的 `packageManager` 字段——项目自己的声明最权威。
2. 目录里现存的原生 lockfile——谁写的谁继续管。
3. 本项目有效配置中唯一匹配的 provider。

provider 直接由 `[deps.<provider>]` 选择，归属由清单和锁文件校验。
如果 `packageManager` 指定了不支持的管理器，归属错误只标出文件和字段，不回显原值，也不据此生成配置建议。

两处矛盾会被拒绝而不是猜测：声明了 `pnpm` 却只有 `yarn.lock`，或同一目录里
存在同一生态下两个不同安装器的 lockfile。二者都会报出具体是哪两个，让你自己决定留哪个。
唯一的例外是 pnpm/uv 原生 workspace 的成员：成员归 workspace 根的共享安装所有，
成员里另一个安装器的 lockfile（例如为单独 npm 部署保留的 `package-lock.json`）
会被搁置并以 note 列出，而不是让整个 workspace 报错。
同理，什么都没声明的成员在启用了多个 provider 时也归 workspace 的安装器，不算歧义。

npm 原生 workspace 的成员是另一回事：它不并入共享安装，仍在成员目录、按成员范围执行，
只是用最近的、在 `workspaces` 里声明了它的祖先的根锁判断冻结。成员自己带锁时用自己的锁。
同一目录里先找 `npm-shrinkwrap.json`，再找 `package-lock.json`，跳过零字节文件。
成员只有空锁时，冻结安装报错。改用成员自己的锁后，`--verify` 会用新锁核对安装时记录的摘要。
成员不再属于工作区且没有本地锁时，旧根锁不能通过校验。祖先搜索不越过有效 `osdk.toml` 所在目录；根锁在这个目录上方时，改在工作区根目录的配置里声明成员。

清单本身无法解析时同样报错而不跳过——静默走过一个坏 `package.json`，
结果会是装了错的项目或什么都没装，却报告成功。

## 冻结安装

osdk 自己检查原生 lockfile 在不在，而不是传一个 flag 就当作已经冻结：

- 有 lockfile → 冻结安装（`npm ci`、`pnpm --frozen-lockfile`、
  yarn berry `--immutable`、yarn classic 与 bun `--frozen-lockfile`）。
- 没有 lockfile → 退回普通安装，并打印一条 `warning:` 说明将会创建 lockfile。

没有子工作区的独立项目和自带锁的叶子成员使用 `--workspaces=false`，安装产物和收据
都留在本地。请先装共享工作区，再单独安装自带锁的成员。npm 会清理其他成员的
`node_modules`，所以两者不能混选。重装共享工作区前，若独立成员已有本地收据，
先把它的 `node_modules` 移到别处。若独立成员本身也是工作区根，请直接选它的子成员，
或将它从外层工作区声明中移除后再装整个内层工作区。

从工作区根目录安装前，osdk 用已选的 npm 离线运行 `npm prefix`。如果 npm 指向另一个
工作区，安装会停止，保留原有产物。`--dry-run` 只展示计划，不启动 npm。

没有本地锁的 npm 成员沿用最近的、在 `workspaces` 里声明了它的祖先的根锁。
单选这样的成员时，osdk 在成员目录用 `--workspace=.` 指定安装范围。即使环境变量
或 `.npmrc` 里选了别的成员，仍按命令里指定的成员安装。
若要安装整个工作区，先取消环境变量和 `.npmrc` 里的 `workspace`、`workspaces`
筛选，否则 osdk 会在执行前报错。根锁被移走后，冻结检查报错并同时写出成员目录和查过的根；
没被任何祖先 `workspaces` 声明的子目录不借用祖先锁。搜索只在有效配置目录及其内部
进行；要沿用该目录上方的根锁，就在工作区根目录的配置里声明成员。同一次选中同一根下的
多个成员时，合并成一条带 `--workspace=<成员>` 的 `npm ci`，只保留所选成员；成员共用
根目录的 `node_modules`，换装另一个成员后先前成员会被判为过期，再次选中会重新安装。
这一条命令只能使用一套设置，因此同组选中的成员必须配置相同的构建脚本权限、环境变量、
源、工具版本（含 `.nvmrc` 等原生文件解析出的 Node 版本）与超时；设置冲突时报错并要求
统一配置，不会把某个成员的构建脚本权限或运行时套用到其他成员。

osdk 从各成员目录解析相对的 `npm_config_userconfig`、`npm_config_globalconfig`、`HOME` 和 `USERPROFILE`，
包括从终端继承的值。两个成员的 `../policy.npmrc` 若指向不同文件，osdk 会在执行前置任务前
报错。指向同一文件时，路径里的 `./` 和 npm 配置键的大小写差异不影响合并。

**为什么不能交给包管理器判断**：`yarn@1.22.19` 和 `bun` 在缺少 lockfile 时
退出码为 0、照常安装，`yarn@1` 甚至会静默接受 berry 的 `--immutable` 然后既不冻结
也不禁脚本。只传参数而不自己检查，会在四款里有两款上静默失效。

CI 里要求必须有 lockfile：

```bash
osdk deps --frozen
```

这会把上面那个退回变成错误，而不是一条容易被忽略的警告。

## monorepo：显式声明子项目

osdk **不会**向下扫描子目录找项目。要管理一个 monorepo 的多个包，在 `[deps]` 里
显式声明它们所在的位置：

```toml
[deps]
roots = ["apps/*", "packages/*"]

[deps.npm]
```

只有匹配到的目录会被检查。**没被 `roots` 覆盖的包不会被发现**——即使它有一份完好的
清单、就躺在旁边。可被自动处理的集合必须是你声明过的集合，否则 `osdk deps` 会给一个
你根本没提到的包装依赖。

每个子项目有自己的地址 `//<路径>:<provider>`。列举时**默认只看当前这一层**，
`--all` 才展开所有子项目：

```
$ osdk deps --list
npm                 stale  /repo

$ osdk deps --list --all --explain
npm                 stale  /repo
//apps/api:npm      stale  /repo/apps/api
    from root: apps/*
//apps/web:npm      stale  /repo/apps/web
    from root: apps/*
//packages/ui:npm   stale  /repo/packages/ui
    from root: packages/*
```

分层只针对**列举**。几十个包的仓库全量列出来会把有用的部分顶出屏幕，而这是个可读性
问题、不是正确性问题。**无操作数的** `osdk deps` 仍覆盖所有声明的 root，避免批量兑现时
悄悄漏掉工作；但一旦给出 provider 名，它只作用于当前工作目录最近的项目 root。

按地址处理单个位置不需要 `--all`。空路径 `//:` 显式表示配置根：

```bash
osdk deps npm                     # 当前目录最近的 npm 项目
osdk deps //:npm                  # 只处理配置根
osdk deps //apps/api:npm          # 只处理这个子项目
osdk deps --skip //apps/web:npm   # 全量兑现时排除一个
osdk deps --list //apps/api:npm   # 只看它，无需 --all
```

### 按位置筛选：`--filter`

裸 provider 名选最近 root；`--filter` 显式扩大到匹配的子项目位置：

```bash
osdk deps --filter 'apps/*'          # apps/ 下所有子项目，不论用哪个包管理器
osdk deps --filter apps/api          # 就这一个
osdk deps --filter 'apps/*' --filter 'packages/ui'   # 可重复，取并集
osdk deps --list --filter 'apps/*'   # 筛选本身就意味着要展开，无需 --all
```

pattern 与 `roots` 是**同一套**写法（下一节），不是第二种方言：一个 `*` 不跨 `/`，
`**` 不支持。同一份配置里两套通配语法是纯粹的认知成本——mise 声明用 `*`、寻址用
`...`，pnpm 至今还留着一个 `legacyDirFiltering` 开关，就是因为在这件事上改过主意。

**匹配不到任何子项目是错误，不是安静地成功**：

```
$ osdk deps --filter 'services/*'
error: `--filter` matched no sub-project: services/*
```

这一点与 pnpm 相反（它的 `failIfNoMatch` 默认关）。理由和 `--verify` 拒绝把「没检查
过的环境」报成干净一样：**「什么都没做」不能读起来像「做完了，没问题」**。CI 里一个
筛到已改名目录的步骤应当失败，而不是什么都没构建却通过。

### 模式的匹配规则

- 支持 `*`（任意字符）与 `?`（单个字符），**逐段匹配**。
- **不支持 `**`**：那等于把声明的 root 变回任意子树遍历，正是这个功能要避免的事。
  需要更深的层级就把它写出来，例如 `apps/*/*`。
- 一个 `*` 永不跨越 `/`，所以 `apps/*` 不会匹配到 `apps/group/nested`。
- `..` 会被拒绝：一份被提交的配置不该能伸到项目外面。
- 匹配不到任何目录不算错误——`apps/*` 在还没有 `apps` 的仓库里是一句前瞻性的声明。

root 里的子项目与顶层项目遵循同一套规则：清单坏了就**报错**，不会跳过。少装一个包却
报告成功，是最难被发现的那种失败。

## 自定义 provider

除了内置的包管理器，`[deps]` 里任何别的名字都是一个自定义步骤：一条你自己的命令，
带上它的输入与产物。形状与 `[tasks]` 同构。

```toml
[deps.codegen]
sources = ["schema/schema.graphql"]   # 变了才重跑
outputs = ["src/generated"]           # 缺了就算过期
run = "pnpm run codegen"
depends = ["pnpm"]                    # 等 pnpm 先把依赖装好
dir = "apps/api"                      # 可选：在子目录里跑
env = { NODE_ENV = "development" }
```

自定义 provider 不需要清单文件——**声明本身就是发现**。它的根是声明它的那份
`osdk.toml` 所在目录，所以 `sources` 与 `outputs` 的相对起点和内置 provider 一致。

`run` **不经过 shell**：命令按空白切分后直接执行。否则同一条 `run` 在不同机器上含义
会不同，而这个字符串是要提交进仓库的。需要管道、重定向一类的写法，请放进一个脚本里
再由 `run` 调用它。

`depends` 决定顺序，`osdk` 会据此排序（声明顺序无关）。构成环时直接报错——随便挑一个
顺序会让某一步在它的输入还不存在时就运行，而报错会指向错误的那个 provider。

::: warning 自定义 provider 一律需要批准
`run` 是一条任意命令，所以它**总是**需要你批准配置——这与内置 provider 不同（声明
装什么不需要）。这也与 `[tasks]` 不同：task 是你显式 `osdk run <名字>` 触发的，
那次调用本身就是授权；而 deps 可以由 `auto` 前置触发。
:::

## 包管理器没装怎么办

`deps` 会自己把它装上，走的是 osdk 平常那条工具安装链——所以来源选择、校验、
CAS 都和 `osdk install` 完全一致，不存在第二套安装逻辑。

工具装进 osdk 的隔离目录，**不会**进你的项目。`deps` 往项目里放的是依赖，
而装依赖的那个包管理器属于工具。

```bash
$ osdk deps
installing node for deps provider `npm`
installing node@26.10.0 ...installed node@26.10.0
npm.cmd install --ignore-scripts
added 2 packages in 827ms
```

CI 里通常希望工具来自一次显式的 `osdk install`，以免某次运行悄悄取到别的版本。
用 `--no-install-tools` 把「自动获取」关掉——它只禁止**获取**，你自己装好的照常可用：

```bash
osdk deps --no-install-tools
```

工具缺失时它会直接失败，并告诉你该跑哪条命令补上。

## 构建脚本默认关闭

依赖的 `preinstall` / `install` / `postinstall` 默认不执行。仅声明装哪些包不会
执行发布者没随包发出的东西，所以声明本身不需要你批准配置。

要打开就需要批准了，因为这时才真的会在本机执行任意代码：

```toml
[deps.pnpm]
allow_build_from_source = true
```

## 换 registry

```toml
[registries.npm]
default = "https://registry.example.com/"
```

改变字节来源需要你批准配置（原因是来源变了，不是因为执行了代码）。
通过 `env` 设 `NPM_CONFIG_REGISTRY` 之类的变量达到同样效果时，同样需要批准——
否则一个写法要批准、另一个绕过去，等于没有门禁。

写了自定义 `run` 的 provider 同样按这里选源。例如只为一个应用装依赖，并且要压过
本机 `.npmrc` 里的镜像：

```toml
[settings.precedence]
npm = "osdk"

[registries.npm]
default = "https://registry.example/"

[deps.pnpm]
run = "pnpm install --frozen-lockfile --filter app"
```

osdk 按这条命令自己的程序名和参数判定，给 pnpm 注入选中的源。命令里写了
`--registry`，或在 `[deps.pnpm].env` 里显式给了 `npm_config_registry` 之类的
源变量时，以你写的为准，osdk 不覆盖；程序不是包管理器的 `run`（脚本、`make`
等）不受影响。`osdk deps --dry-run --explain` 的 `sources:` 一行说明这次的结论。

覆盖 `[deps.npm].run` 后，osdk 默认跟踪项目里的 `package.json`、
`npm-shrinkwrap.json` 和 `package-lock.json`。自定义命令读取别处的锁时，
用 `sources` 列出全部输入。这个列表会替换默认值。

## 完整配置

```toml
[deps]
disable = ["npm"]           # 即使上层启用了也在此关闭

[deps.pnpm]
auto = true                 # 默认值：允许在 install / run / exec 前自动兑现
sources = ["package.json"]  # 参与新鲜度判定的文件（替换默认值）
outputs = ["node_modules"]  # 缺失即视为过期（替换默认值）
dir = "apps/api"            # 在子目录里运行
depends = ["npm"]           # 先兑现另一个 provider
timeout = "10m"
registries.npm.default = "https://registry.npmjs.org/"
allow_build_from_source = false
env = { CI = "1" }
```

## 校验已装环境：`osdk deps --verify`

新鲜度回答的是「输入变了吗」，它**看不见**别的工具动过 `node_modules` 或
`site-packages`——哈希是对输入算的。`--verify` 读包管理器**自己写的收据**来回答
「装的东西还是当初那些吗」：

```bash
osdk deps --verify
```

两层，便宜的先跑：

- **L1**：原生 lockfile 的 sha256 是否仍等于 `osdk.lock` 记录的值。能抓到「lock 没动
  所以哈希也没变，但环境被别的工具重建过」这种漂移。
- **L2**：收据里每一条是否还在、尺寸与摘要是否还对。收据按包管理器而定：

  | 包管理器 | 读的收据 | 粒度 |
  | --- | --- | --- |
  | pip / uv | `dist-info/RECORD` | 逐文件 size + sha256 |
  | npm | `node_modules/.package-lock.json` | 逐包 version + integrity |
  | pnpm | v3 / v10 store 的包索引 | 逐文件 size + sha512 |
  | yarn | 不支持，如实报告 | — |

  用 `osdk deps pnpm --verify` 单独校验 pnpm 项目。支持 pnpm 9 的 v3 store 和
  pnpm 10 的 v10 store。校验需要默认虚拟 store `node_modules/.pnpm`、项目的
  `pnpm-lock.yaml` 和安装时使用的 store。
  某个索引缺失或无法读取时，输出会给出预期索引路径和 store 版本，继续检查其他可读索引，
  并以非零状态退出。

  yarn 明确不做：Berry 的 PnP 把依赖放在单个 zip 支撑的存储里，没有可逐包比对的
  目录树。与其加一个不管环境怎样都会通过的判据，不如如实说不支持。

发现问题时退出码非 0，可以直接当 CI 门禁。输出会同时报「检查了多少条」——
「0 个问题」和「什么都没检查」不该读起来一样，所以没有收据可读时它**报错而不是通过**。

实测能抓到的篡改：删掉包内一个文件、改一个文件的内容、删掉整个已装包、就地把
某个包的 `version` 换掉。倒数第二种最隐蔽——目录在、文件数对，只有版本不符。

pnpm 上还多抓到一种 npm 收据抓不到的：**改动后文件长度不变**。因为逐文件摘要在，
翻转一个字节也会被报出来；而只到包粒度的收据对此毫无反应。

::: warning 发现篡改后不要只是重跑安装
实测 `uv pip sync` **不会**修复被改过的文件，而且被篡改的内容可能已经进了工具的
全局缓存（一个被改过的文件曾让之后每个新建的 venv 都从坏缓存复制）。正确做法是
清缓存后重装。
:::

## 新鲜度

`deps` 记录上一次成功运行的输入哈希，下次比对。哈希包含 `sources` 的内容
**和实际执行的命令**（含环境变量——yarn berry 靠 `YARN_ENABLE_SCRIPTS` 禁脚本，
不算进去会把两次材料不同的运行判成同一次）。

状态写在 osdk 的缓存目录里，不写进你的项目。`--force` 可以跳过判定强制运行。

未声明 `sources`、或声明后一个文件都没匹配上，一律不算「新鲜」——
一个匹配不到任何文件的判据恒为真，那会把「什么都没检查」伪装成「没有变化」。

Python 的 `requirements.txt` 常用 `-r`、`-c` 引用其他文件。osdk 会把这些被引用的
本地文件一并纳入新鲜度判定：只改 `requirements/base.txt` 或 `constraints.txt` 也会
重新安装，不会因为入口文件没变就报「已是最新」。引用的是 `file:` URI、远程 URL、
`${VAR}` 路径或标准输入（`-`）时，osdk 不解析 URI、不联网、不展开变量、也不读取
stdin，而是把这次判定视为不新鲜，并在 `osdk deps --explain` 的
`tracked inputs incomplete` 里说明原因；`--force` 仍可强制运行。

`deps.<provider>.run` 现在也覆盖内置命令；推荐 argv 数组，例如 `run = ["pnpm", "install", "--offline"]`，保留参数边界。覆盖命令需要 trust，无法保证 frozen 或禁用脚本；调用包管理器的覆盖命令仍按 `registries` 选源（见[换 registry](#换-registry)）。`timeout = "5m"` 限制每条命令及其进程树；`outputs = []` 关闭输出跟踪。旧包源字段已移除，迁移方式见下文。

### 按项目声明依赖

子项目无需 osdk 配置。根配置选择 provider，并逐字段覆盖默认值：

```toml
[deps]
roots = ["apps/*"]
[deps.npm]
[deps.pnpm]
[deps.projects."services/api".pip-requirements]
auto = false
[deps.projects."apps/web"]
disable = ["pnpm"]
[deps.projects."apps/web".npm]
outputs = []
```

`auto = false` 仍可显式执行 `osdk deps`；`disable` 从执行计划移除 provider。列表替换默认值，空列表有效；env 按键合并。先根据清单/锁文件判断归属，再应用筛选；冲突锁或多个候选安装器报错。重叠 roots 按规范项目路径/provider 去重，从子目录调用也不会重复。重叠项目配置不一致时报错。`--filter .` 可选择根，其余过滤会排除根；`--list --all --explain` 展示选择来源、有效选项及命令。`[task].roots` 单独负责任务聚合。

pnpm、uv 原生 workspace 仅从显式声明的根展开，原生成员模式与排除规则决定成员范围，不自动合并无关嵌套项目。选择成员会明确说明扩大为一次共享根安装。uv workspace 使用 `uv sync --all-packages`，普通根 sync 不代表覆盖所有成员。共享选项（含 auto/disable、命令、索引）必须一致；冲突及成员独立锁文件（与 workspace 同一安装器，如成员里的 `pnpm-lock.yaml`）报错。成员里**其他安装器**的锁文件（如为单独 npm 部署保留的 `package-lock.json`）不参与归属判断：共享安装在根执行，pnpm 自身也会忽略它；osdk 不读不改该文件，只在 `--list --explain` 中以 `note:` 列出。成员既无 `packageManager` 声明、也无 workspace 安装器的锁文件时，即使同生态还启用了其他 provider（例如为仓库里另一个独立项目启用的 `[deps.npm]`），也归 workspace 安装器所有，不报歧义；workspace 之外的目录仍按原规则报歧义。成员自己的 `packageManager` 声明仍然生效，workspace 根与独立项目同目录双锁仍报错。freshness 包含 workspace 定义、成员路径与清单、共享锁、有效配置和已安装工具版本。成功的原生安装覆盖范围记录在缓存 deps 状态中；自定义覆盖命令的范围无法验证。同一 osdk 缓存内按项目串行安装和记录状态。原生递归模式需要目录前缀（`packages/**`），拒绝裸 `**`。

显式继承：子项目 `osdk.toml` 可设置 `extends = "../../osdk.toml"`。目录嵌套不会自动继承。优先级为 CLI/环境变量、子文件字段、显式继承的祖先字段、用户配置、默认值。映射按键合并（包括 env），标量与列表替换，`false`、`[]` 都是有效覆盖。继承的依赖 sources/outputs/dir 与任务 dir/file 路径属于声明它的文件。发现 roots/projects 留在根目录，已发现的子配置不能重定义整个目录。继承子项目以根项目声明为默认，显式 provider 字段优先；独立子配置自行声明 provider。根/子目录调用依赖使用同一目录与有效 provider/工具选项。继承链中每个可执行或改变来源的配置都单独检查信任，信任子文件不代表信任父文件。自身循环、非祖先引用及越过仓库边界均报错。`[task].roots` 仍单独负责聚合；继承的 runner 默认值转换到具体子任务。


迁移：显式 `sources`/`outputs` 路径统一属于声明它的配置文件，根配置声明子项目时需要项目路径前缀（如 `sources = ["apps/api/package.json"]`）；内置默认路径仍属于识别的项目。`sources = []` 去掉默认输入，无法证明 freshness；pnpm 和 uv 的共享安装仍保留必需的成员与锁输入。自动准备工具会应用子项目工具选项和来源设置；共享 workspace 要求有效工具上下文一致。

裸 `depends` 名称限定同项目或共享 workspace 内的 provider；跨安装单元使用 `//path:provider`。依赖顺序不会隐式启用未选择的 provider。共享成员的包管理器版本声明冲突会报错。
用 `osdk run deps-monorepo-live` 验证小型 npm 和 Python 项目。任务先运行 `deps-monorepo-selftest`，
检查退出码、环境隔离、URL 脱敏、超时记录和进程树清理。随后检查安装产物、工作区覆盖范围、
成员变更、配置继承、自动安装、禁用规则，以及锁定和离线模式下的失败场景。
子配置可用 `disable = []` 清空继承的禁用列表。

如需保留每条命令的记录，运行
`python scripts/test-deps-monorepo.py --bin target/debug/osdk --record-dir <目录>`。
子进程使用独立的状态和缓存目录，不继承外部的索引、代理或工具链设置。
日志会隐藏 URL 中的凭据和敏感查询参数。

## 包源与原生配置优先级

`tools` 声明工具和版本，`sources` 控制工具归档下载，`registries` 是项目包源的统一入口。
exec、shim 和 deps 共用同一组适配器，配置不会改写 `.npmrc`、`pyproject.toml` 等原生文件。

```toml
[settings.precedence]
tools = "osdk"       # 或 "native"；默认 osdk
packages = "native"  # 或 "osdk"；默认保留原生显式配置

[registries.npm]
default = "https://registry.npmjs.org/"

[registries.python]
default = "https://pypi.org/simple/"
indexes = ["https://packages.example.org/simple/"]

[registries.go]
proxy = "https://proxy.golang.org,direct"
```

- 本次命令行源参数和进程中显式源变量优先；`deps.env` 是本次子进程环境。`packages` 只决定 osdk 显式配置和原生文件之间的顺序，不对认证排序。
- 自定义 `deps.<provider>.run` 同样经过这组适配器：按这条命令的程序名（`npm`、`pnpm`、`yarn`、`bun`、`deno`、`uv`、`go mod` 等）和它自己的参数判定，规则与内置命令相同——显式源参数（如 `--registry`）、改变目录或原生配置的参数（如 `--dir`、`--config`）、`deps.env` 或进程环境里显式的源变量都直通、不注入；程序不是包管理器的命令（脚本、`make` 等）不注入任何源变量。
- `packages = "native"` 保留原生源、scope、认证、代理和 TLS 配置链；`"osdk"` 仅覆盖声明的默认源/附加索引，scope 与认证保持原生。缺少覆盖时委托原生配置；自动镜像不得覆盖显式原生配置。uv 的复杂原生表采用保守整组保留，不尝试重写命名索引或包绑定。
- npm、pnpm、Yarn Classic、Yarn Berry、Bun 使用各自变量：`npm_config_registry`、`npm_config_registry` + `pnpm_config_registry`（pnpm 10/11）、`YARN_REGISTRY`、`YARN_NPM_REGISTRY_SERVER`、`BUN_CONFIG_REGISTRY`。Yarn major 必须已知；不会把 Node 版本当作 Yarn major。pnpm 工作区配置委托 pnpm 解析。
- Python 两种 deps provider 都运行 uv。`default` 是最低优先级默认索引；`indexes` 是按声明顺序排列的显式附加索引，保留 `first-index`，不是请求失败后的镜像 fallback。命名索引、包绑定和认证插值继续放在原生配置。
- `urls` 仍是只用于默认源的匿名镜像候选；全部不可用时在启动包管理器前失败，不在安装失败后重跑生命周期脚本。离线不探测，原生安装由其离线参数约束。
- `default = ""` 清除继承的 osdk 默认覆盖并关闭该项自动镜像；`indexes = []` 清除 osdk 附加索引。两者不删除原生配置。`urls = []` 保留原来的内置候选含义。
- 用户层到项目层的 `registries` 整段替换；显式 `extends` 按字段合并、数组替换。`[deps.<provider>.registries]` 使用相同 schema，作为该 provider 的整段局部替换。Cargo、Deno 和自定义 deps 不接受此局部字段；使用原生配置和 `env`。Go 保留 GOPROXY 的逗号/竖线语义，不统一成 URL 重试列表。
- `osdk current` 显示工具选择来源及策略；`osdk deps --dry-run --explain` 显示包源决策（自定义 `run` 也输出 `sources:` 结论）、发现的原生候选文件和工具选择。原生链最终赢家由包管理器解析，不能确定的来源不会被声称已解析。原生文件、源相关环境及配置参与不透明 freshness 哈希；凭据不写入显示命令或 osdk.lock。自定义命令的参数和环境在显示中整体隐藏；原生子进程自己的输出由原生工具负责脱敏。

### 迁移

删除旧 `[deps.<provider>].index` / `extra_index`，不提供兼容别名。默认源迁移到
`registries.npm.default` 或 `registries.python.default`；只有确实需要额外 Python 索引时才设置 `registries.python.indexes`。
项目局部例外可写成 `deps.uv.registries.python.default = "https://example.org/simple/"`。
未知字段正常报错，不能静默接受 Cargo/Deno 的虚构通用源字段。

工具来源排序、冲突处理、分生态覆盖及 uv 配置边界见[包管理器优先级](../tools/package-managers#可配置的声明优先级)。explain 复用工具选择证据；freshness 输入文件不等于原生有效配置发现链。


### 主动启用外部工具执行

`tool_order` 还接受 `system`，但必须明确列出；默认值和 `[]` 都禁用它。[系统工具参考](../config/tool-selection#system-tools) 列出适配器、home 优先于 PATH、Windows 仅 `.exe` 的限制、探测及示例。外部工具是绝对执行目标，不伪装成托管版本或安装。显式 CLI 版本、托管锁重放及 frozen deps 保持权威；非 frozen deps 可使用未固定的外部工具，该策略下每次重新验证，不为外部路径写可移植 receipt。动态包工具的运行时 receipt 仍保持托管，不允许与 system 执行混用。
