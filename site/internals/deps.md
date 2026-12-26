# 应用依赖的实现

本页讲 `osdk deps` 内部怎么组织、以及几处取舍为什么是这样。用法见
[应用依赖](../guide/project/deps)。

## 为什么是独立子系统

osdk 原本只有「装一个工具」这一种语义。即便处理得最深的 npm 也是如此：
`npm:<pkg>` backend 会装某个工具自身的完整依赖树，而项目级编排
（`npm_tools.rs`）做的是「把一个包加进 `package.json` 并装好」——粒度是
**逐个依赖**，不是「读整份清单一次兑现应用环境」。

`deps` 补的正是后者。它不重做包管理器已经做得很好的事（解析、下载、写 lock），
只接管 osdk 更适合拿的那几处判断：选哪个 installer、能不能冻结、registry 策略、
把结果读回来、把身份记进 lock。

## 模块划分

```
crates/osdk-core/src/deps/
├── mod.rs      公共层：provider 静态表、discover、select_installer、plan 分派
├── node.rs     Node 系四个 provider 的命令构造与 yarn 分线
└── state.rs    新鲜度状态的读写与判定
crates/osdk-cli/src/deps_cmd.rs   CLI 编排与呈现
```

整个 `deps` 模块挂在 `install` feature 之后（`lib.rs` 里
`#[cfg(feature = "install")] pub mod deps;`）。shim 从不兑现依赖闭包，
所以它的构建里根本没有这些代码。实测 shim 体积因此几乎不变
（+0.05%，属噪声量级）。

同样的理由，`deps` **没有给 `Backend` trait 加任何方法**。
`Registry::new()` 会把全部 backend 实例化成 `Arc<dyn Backend>`，
trait 上每多一个方法就多一条 vtable 条目、链接器无法证明它不可达——
这条曾让 shim 白背 5.15 MB。取真实 bin 路径用的是已有的
`Backend::bin_paths`。

## 为什么不走 shim

`deps` 会使用它为依赖安装选定的包管理器版本。刚装好的工具版本可能尚未写入项目声明，
而无声明的 shim 会尝试[原 PATH 上的程序](../guide/config/tool-selection#unselected-shims)。
因此 `deps` 用 `Backend::bin_paths` 拿实际的包管理器路径，并把关联 Node 的 bin 目录前置
到子进程 PATH，供依赖脚本直接调用 `node`。

## 冻结判据由 osdk 自己持有

这是本子系统最关键的一处设计，来自对四款 installer 的实测（版本见下）：

| installer | 缺 lockfile 时「冻结」命令的行为 |
| --- | --- |
| npm 10.9.8 | `npm ci` exit=1，`EUSAGE` |
| pnpm 12.5.1 | exit=1，`ERR_PNPM_NO_LOCKFILE` |
| yarn berry 4.6.0 | exit=1，`YN0028` |
| **yarn classic 1.22.19** | **exit=0，照常安装，不写 lock** |
| **bun 1.4.2** | **exit=0，照常安装，不写 lock** |

后两行是整个设计的理由：把「是否冻结」交给包管理器判断，会在四款里有两款上
**静默失效**——命令成功、没有警告、只是没有冻结。而 `yarn@1` 还会静默接受 berry 的
`--immutable` 并且既不冻结也不禁脚本，是其中最糟的一种失败形态，因为它看起来
像成功了。

所以 osdk 先自己看 lockfile 在不在，据此决定用哪套参数；退回时
**显式报告**而不是静默降级。`--frozen` 把这个退回变成错误。

## yarn 必须按 major 分线

classic 与 berry 在两个要紧的参数上都不一样，而且不是「名字不同」而是
「一方会静默接受另一方的参数并忽略」：

| | 冻结 | 禁脚本 |
| --- | --- | --- |
| classic 1.x | `--frozen-lockfile` | `--ignore-scripts` |
| berry 2+ | `--immutable` | `YARN_ENABLE_SCRIPTS=false` |

berry 4.6.0 **不接受** `--ignore-scripts`，会直接
`Unknown Syntax Error: Unsupported option name`（其 `install` 只认
`--json` / `--immutable` / `--immutable-cache` / `--refresh-lockfile` /
`--check-cache` / `--check-resolutions` / `--inline-builds` / `--mode`），
所以禁脚本只能走环境变量。

版本来源是 `packageManager` 字段；取不到时按 berry 处理——因为 berry 在缺
lockfile 时会**明确失败**，而 classic 会静默继续，猜错的代价不对称。

顺带一个实测差异：pnpm 12.5.1 与 bun 默认就拦依赖的构建脚本
（pnpm 12 因此会 `ERR_PNPM_IGNORED_BUILDS` 并提示 `pnpm approve-builds`），
但 osdk 仍然显式传 `--ignore-scripts`，不依赖某个版本的默认值。

## 列举分层，无操作数的批量兑现不分层

`--list` 默认只列当前 config root，`--all` 才展开 `[deps].roots`。这个不对称是刻意的，
而且方向不能反过来。

列举是**可读性**问题：几十个包的仓库全量列出来，会把「我这一层现在是什么状态」顶出
屏幕。mise 的 `mise tasks` 与 `mise tasks --all` 是同一取舍（前者只列当前 config_root
及其父级），可以互为印证。

兑现是**正确性**问题，但两种调用不能混为一谈：无操作数的 `osdk deps` 是全量批处理，
仍覆盖所有声明的 root；带裸 provider 名的调用是定点操作，只能命中当前工作目录最近的
那个 root。否则 `osdk deps uv` 会越界触发所有同名子项目。完整地址则精确命中：
`//:uv` 表示配置根，`//apps/api:uv` 表示声明的子项目。

所以 `wants_rooted` 只有在无操作数批处理、`--all`、`--filter` 或非空 rooted path 时展开。
测试不只数标签，而是数 `would run in` 并核对 cwd；根目录裸名、子目录裸名、`//:provider`
与 `//path:provider` 四种输入都必须各自产生且只产生一个 RunPlan。

测试里还有一处值得记：`--dry-run` 的输出打的是**目录路径**而不是 rooted id，所以证明
「兑现覆盖了子项目」要匹配路径、并数 `would run in` 的出现次数。第一版断言匹配的是
`//apps/api:npm`，失败原因与被测性质无关——输出格式，不是覆盖范围。

分层带来一个如实记下的副作用：**纯 `--list` 不再展开 roots，所以子项目里一份坏清单在
纯列举下不会被发现**。fail-closed 本身没有变松——兑现、`--list --all`、以及点名某个
rooted id 时，坏清单一律报错。但「列举一下看看」不再顺带是一次全仓库校验；要那个效果
就写 `--all`。接线时这条正是由一个既有测试抓出来的：
`a_broken_manifest_inside_a_root_fails_closed` 靠 `--list` 才能碰到坏的兄弟目录，
分层后它必须显式要求展开。

## monorepo roots：逐段匹配，而不是「扫完再过滤」

`discover_in_roots` 按 pattern 的段逐层下降：遇到字面段就 `join`，遇到通配段才
`read_dir` **那一层**。这与「先遍历子树再用 pattern 过滤」在结果上可能一样，在性质上
完全不同——后者必须读遍每个目录才能决定，而且少一个过滤条件就静默变成全仓库爬取。
逐段下降让「只看声明过的地方」成为结构性事实，而不是依赖某个过滤分支永远正确。

不支持 `**`。它会把声明的 root 还原成任意子树遍历，恰恰是这个功能存在的理由，所以是
**不支持**而非「支持但受限」。要更深的层级就显式写出来（`apps/*/*`）。

`glob_matches` 拒绝任何含分隔符的名字。当前所有调用方都只传单个目录名，所以这条今天
不改变任何行为——但一个**能**跨分隔符的匹配器意味着下一个传多段字符串的调用方会静默
得到子树爬取。这个保证属于函数本身，不该依赖每个调用方都记得。

### 一条「注入不变红」的排查，以及它改进了什么

核心不变量的注入验证第一次**没红**。排查后发现有两层原因，都值得记下来：

1. 我最初的注入是「把字面段也走通配分支」。这在语义上**不构成缺陷**——
   `glob_matches("apps", name)` 仍然只接受 `apps`，改的只是「多读一次目录去确认
   `join` 已经知道的事」。
2. 真正承重的分支是 `glob_matches` 那次调用。但把它换成 `true` 也没红，因为当时所有
   fixture 用的都是 `apps/*`，其唯一通配段是裸 `*`——它**本来就该**匹配每个目录。
   于是「接受任意名字」与「正确匹配」产出完全相同的结果，**过滤器从未被真正测到**。

补了一条用 `api-*` 的测试（`api-v1`/`api-v2` 该中，紧邻的 `web-v1` 该不中），
把 `glob_matches` 换成 `true` 后它确实变红。这是 AGENTS.md 「探针必须落在被测机制
之内」的一个具体形态：**一个只用了裸 `*` 的 fixture，测不出通配过滤器。**

## 自定义 provider：三个字段改 Cow，而不是整体改 String

自定义 provider 的名字来自配置，是运行时的 `String`；而内置 provider 表是静态的
`&'static str`。全面改成 `String` 会让每个内置条目都要分配，且 diff 波及 40 余处。

实际只有三个字段真的承载「provider 名字」：`DetectedProject::provider`、
`InstallerChoice::provider`、`RunPlan::tool`。这三处改成
`Cow<'static, str>`——内置路径仍是 `Borrowed`、不分配，自定义路径是 `Owned`。
静态 schema 表完全不动。

`Resolved::schema` 相应变成 `Option`。这不是为了绕开类型，而是**没有内置 schema
恰恰就是「自定义」的定义**，用 `Option` 表达比用一个哨兵值或报错更贴近事实。
自定义 provider 的 `sources`/`outputs` 因此直接取配置里声明的那些——它没有默认值可
回落。声明为空则意味着「无法确立新鲜度」，于是每次都跑；而不是当成「永远新鲜」，
那正是空洞成立的陷阱。

自定义 provider 的 `outputs` 一律按 **required** 处理：用户把它们写下来就是宣称这一步
会产出它们，缺了就说明这一步没有兑现承诺。内置 provider 保留自己那套
required / optional-once-seen 的混合。

## `run` 不经过 shell

命令按空白切分后直接执行。交给 `cmd.exe` 或 `sh` 会让同一条 `run` 在不同机器上含义
不同，而这个字符串是要提交的；引号规则也会变成一个可移植性陷阱。需要 shell 特性的，
放进脚本再由 `run` 调用。

程序解析上自定义 provider 走另一条路：它不带自己的工具，所以没有 install 目录可搜，
直接把名字交给操作系统按 PATH 查找——而子进程拿到的 PATH 是「先解析出的工具，再继承
的那份」，所以 `depends` 装好的东西能被找到。

## 自定义 `run` 也走包源适配器

包源适配器 `package_sources::apply` 按**程序名和这条命令自己的参数**判定，与 exec、
shim 用的是同一个入口。它不需要知道计划是内置的还是自定义的，所以 deps 也不该替它
区分。早先两处调用都包在 `config.run.is_none()` 里，后果是：为了加一个 `--filter`
而写的 `[deps.pnpm] run = "pnpm install --filter app"`，会静默丢掉 `[registries.npm]`
和 `[settings.precedence] npm = "osdk"`。`osdk registry test pnpm` 显示选中了配置的
源，`osdk deps` 实际启动的 pnpm 却仍读本机 `.npmrc` 里的镜像；没有任何报错，只表现
为镜像缺版本时的一次安装失败。

去掉这个条件后，判定规则没有任何变化，例外全部来自适配器原有的规则：

- 显式源参数、改变目录或原生配置的参数直通；
- `deps.env` 本来就进入计划的 `env`，与进程环境一起构成「显式源变量」，命中即直通；
- 程序不是适配器认识的包管理器时返回 `native command; no package-source adapter`，
  环境原样不动——`run = "make deps"` 的行为与以前完全一致。

freshness 不需要另开分支。规划阶段注入的源写进计划的 `env`，而 `freshness_command`
哈希的就是整个计划；执行后、记录前把 `env` 恢复成规划时那份，判定与记录用的是同一份
材料，所以自定义 `run` 跑完能变成 fresh，源一变又会变 stale。

执行阶段要再判定一次（规划时离线、不探测，`urls` 候选只能在这里选），但它从
`Resolved::declared_env`——源选择注入**之前**的计划环境——开始，而不是从规划注入过的
那份开始。否则适配器会把 osdk 自己注入的 `pnpm_config_registry` 当成「显式源变量」，
结果不变（直通，保留规划时的值），`--explain` 却在第二行声称
`native environment pnpm_config_registry has invocation priority`，与第一行的
`selected` 自相矛盾。规划注入只来自不需要探测的 `default`，所以从声明环境重新判定
得到同一个值。

适配器与 freshness 清单（`native_files`、`invocation_files`）必须按同一个程序名挑选
原生文件，二者共用 `adapter_program`：取文件名（`/`、`\` 两种分隔符都认）、去掉
`.exe` / `.cmd`。内置计划的程序名本来就是裸名，差异只出现在自定义 `run` 上——
`run = "uv.exe sync"` 曾被当作 uv 注入索引，freshness 却哈希 npm 的原生文件，改了
`uv.toml` 也仍显示 fresh。

## depends 决定顺序，环是错误

`order_by_depends` 做拓扑排序。环报错而不是随便挑一个顺序：挑了就会让某一步在它的
输入还不存在时运行，而失败信息会指向错误的 provider。指向未配置的 provider 的依赖被
忽略——那是空操作而非矛盾，一个被禁用的 provider 没有什么可等的。

## 一处「注入不变红」反而揭示了代码问题

`plan_custom` 最初有两道检查：先 `command.is_empty()`，再 `parts.next()` 返回 `None`
时报错。给任一道注入缺陷都**看不出变化**，因为另一道仍会拒绝。

这不是测试写得不好，而是**一道移除后不可见的防线不能被信任它还在**。已收敛为单一判据，
并验证注入后确实变红。

同类地，`plan` 的生态分派去掉了兜底分支：现在每个生态都有实现，新增一个应当在**编译期**
失败，而不是在运行时打印一句「这个生态还没实现」。

## go / cargo / deno：为什么没有「禁脚本」开关

Node 与 Python 都需要显式关掉构建脚本，这三个不需要——不是省略，而是**取依赖阶段
没有这个口子**。实测（go 1.27.1 / cargo 1.98.0 / deno 2.9.6）：

- `cargo fetch` 之后 `target/` **不存在**，说明 `build.rs` 根本没跑；构建脚本是
  `cargo build` 的事。
- `go mod download` 在项目里不留任何产物。
- `deno install` 不创建 `node_modules`。

所以为了「与 npm 对称」给它们加一个 `--ignore-scripts` 一类的参数，结果只会是被工具
拒绝、或者静默什么都不做——两者都比不加更糟。`no_script_suppressing_flag_is_invented`
这条测试专门守着这件事。

三者的冻结模式都是**真的**，这与 Node 那轮形成对照（yarn classic 与 bun 在缺 lock 时
exit=0 照常安装）。而且 **cargo 的 `--locked` 比本子系统里任何别的冻结都严**：lock
仅仅过期它也 exit=101，而 uv 的 `--frozen` 会按旧 lock 静默装完。这说明「`--locked`
在各生态语义一致」是个错误假设，每个生态都必须单独核准。

### GOTOOLCHAIN 与 UV_PYTHON_DOWNLOADS 是同一类问题

`GOTOOLCHAIN` 默认 `auto`：`go.mod` 要求更新的 Go 时，go 会主动
`go: downloading go1.99.0` 去换工具链（实测行为，本例因该版本不存在而失败，但**尝试
下载这件事已经发生**）。那就意味着实际跑的 Go 不是 osdk 选定、也不是 osdk 校验过的
那个——与 uv 自行下载解释器完全同构。两处都显式钉住：`GOTOOLCHAIN=local`、
`UV_PYTHON_DOWNLOADS=never`。

`CARGO_HOME` 无需新增约定：`backend/rust.rs:39-40` 已经把它指向 `<data>/cargo`，
deps 沿用即可，也因此不会与用户自己的 `~/.cargo` 混在一起。

### 一条被淘汰的测试

最初写了一条「`go.mod` 不会被当作 Node 清单解析」。它**永远不会失败**——
`node::declared_manager` 开头就有 `ecosystem != Node` 的早退，所以即使分派错了也无害。
这正是「探针落在被测机制之外」：注入 catch-all 分派后它仍然全绿。

换成了「这些清单确实被校验、坏清单不会被跳过」，并验证了它在注入「不校验」时会红。
不过分派本身还是改成了**穷尽 match、去掉 `_` 分支**：编译器强制补一条 arm，比将来从
用户那里发现漏接要便宜。

### 暂不支持 bundler / composer 是硬约束，不是取舍

`backend/registry.rs:21-36` 里没有 ruby、没有 php，所以 D2 那条「缺包管理器就自动装」
对这两个生态**走不通**。把无法兑现前置条件的 provider 列进表，用户会得到「声明了、
探测到了、装工具那步失败」——比明确不支持更糟。要支持得先加语言后端，那是另一件事。

## 深度校验：判据由实测筛出，而不是由合理性筛出

设计最初写的 L2 判据是「`pyvenv.cfg` 的 creator/解释器仍是记录的那个」加「关键包
元数据存在」。实现前先把每条候选判据对着真实篡改测了一遍，结果这两条**淘汰了**：

| 篡改 | pyvenv.cfg | dist-info 存在 | **RECORD 逐文件** |
| --- | --- | --- | --- |
| 删掉包内一个文件 | 未发现 | 未发现 | **发现** |
| 改一个文件的内容 | 未发现 | 未发现 | **发现** |

原因很直接：它们检查的是**环境怎么建的**，而篡改动的是**环境里装了什么**。这正是
AGENTS.md 说的「断言与被测机制脱离」——保留它们只会让 `--verify` 通过一个已经坏掉的
环境，比没有这层更糟。

留下的是包管理器**自己写的收据**：Python 的 `dist-info/RECORD`（实测 idna 3.10 的
15 行里 14 行带 size 与 sha256）、npm 的 `node_modules/.package-lock.json`
（逐包 version 与 integrity）、pnpm 的 store 索引（逐文件 size 与 sha512，见下）。
osdk 读它们而不另造第二份依赖图——与「原生 lock 才是真相」是同一个判断。

比较 size 而不是 sha256，是因为它抓到的是同一类篡改（实测追加一行让 13239 变
13251）而成本低得多；一个因为慢而没人跑的校验保护不了任何东西。sha256 仍在 RECORD
里，将来若要 `--verify --deep` 可以再用。

### 反向控制暴露出的更严重的一件事

「干净环境必须全部通过」这一条第一次**没通过**：新建的 venv 仍报 1 处尺寸不匹配。
排查结论不是判据误报，而是 **`uv` 把被篡改的文件写进了它的全局缓存**，此后每个新
venv 都从坏缓存复制。换全新 `UV_CACHE_DIR` 后归零。

这件事有两层含义。方法论上，它正是 AGENTS.md「复用了被污染的状态」那一族——若当时把
「干净环境也报错」当成判据不可靠而放弃 L2，结论会完全反过来。产品上，它说明
**`uv pip sync` 不校验已装文件的内容**（实测被改过的 `core.py` 在 sync 之后仍带着
篡改），所以「重跑一遍就好」并不成立，`--verify` 失败时给出的建议是清缓存 + 重装。

### pnpm：收据在 store 里，地址从 lock 算出来

`node_modules/.modules.yaml` 提供 `storeDir`。osdk 用 YAML 解析器读取它，
同样接受 pnpm 10 实际写出的 JSON 对象。`storeDir` 按清单原文作为索引路径前缀，
后缀由本机 `Path` 拼接，因此跨平台读取时可能混用 `/` 和 `\`，不保证是宿主绝对路径。
逐文件大小和 SHA-512 来自 store 的 JSON 索引，地址由 `pnpm-lock.yaml` 里的包标识
和 tarball integrity 决定。

- pnpm 9 的 v3 布局是 `files/<前两位>/<其余完整摘要>-index.json`。
- pnpm 10 的 v10 布局是 `index/<前两位>/<接下来的 62 位>-<包标识>.json`。
  registry 包标识是 `name@version`，其中 `/` 等路径特殊字符按 pnpm 的规则替换为 `+`。

两种布局都将 tarball 的 SHA-512 从 base64 转成十六进制后计算地址。索引中的每条文件记录
都必须带有效的 SHA-512 摘要。索引缺失、无法读取或解析时，L2 报告完整路径、store 版本和
原因。其他包仍会按各自的索引检查，输出保留已检查条目的数量。同样长度的文件改动会报告
实际与记录的 SHA-512。

dispatch 顺序也是承重的：先看 `.pnpm` 目录再回落 npm。一次 npm 安装之后再用 pnpm
装，旧的 `.package-lock.json` 会留在原地；读它就是在校验一份**已经不是当前安装**的
树，而且是静默地校验。

yarn 维持不支持：Berry 的 PnP 把依赖放进单个 zip 支撑的存储，没有可逐包比对的目录
树。加一个不管环境怎样都会通过的判据，比承认不支持更糟——这一节开头淘汰
`pyvenv.cfg` 判据用的就是同一条理由。

### 「无法检查」不等于「检查通过」

没有收据可读时，L2 报 `ReceiptMissing` 而不是返回一份空的干净报告。`checked == 0`
且没有 finding 会是一次空洞通过——把「什么都没检查」伪装成「没有问题」。报告里因此
一并给出检查了多少条。

`--verify` 在任何安装动作之前短路返回：它是一次检查，不是会改变环境的命令。

## Python：两处与 Node 不对称的地方

两条都来自 2026-09-22 的实测（uv 0.12.17 / CPython 3.12.14），判据同 Node 那轮——
造一个只有 sdist 的包、其 `setup.py` 写标记文件，用**标记文件是否存在**判定源码构建
是否真发生，不看退出码。

**一、禁源码构建只能用 flag，不能用环境变量。** `UV_NO_BUILD=1` 在
`uv pip install` 上被**静默忽略**（exit=0、标记文件存在、源码照样构建），只有
`uv sync` 识别它。`uv pip install --help` 里 `--no-build` 没有 `[env:]` 标注，
而同页的 `--no-build-isolation` 有——同一个变量名在两个子命令上行为不同。

这与 yarn **恰好相反**：berry 拒绝 `--ignore-scripts`，只能靠
`YARN_ENABLE_SCRIPTS=false`。所以 Node 侧「env 是等效手段」的经验**不能平移**到
Python。若按对称性推导，写出来会是一个看起来生效、实际每次都在本机构建源码的开关。

**二、`--frozen` 不等于「lock 当令」。** lock 与 `pyproject.toml` 不一致时
`uv sync --frozen` 仍 exit=0 并按旧 lock 装（新加的依赖没装上），因为它的语义只是
「不更新 lock」。要校验一致性得用 `--locked`。`npm ci` 在同样情形下会失败，所以两个
生态不对称，osdk 对 uv 两个 flag 都传。

**三、顶层 requirements 不能交给 `pip sync`。** 实测只有
`aiohttp==3.14.3` 的文件经 `uv pip sync` 后只装 aiohttp，不装 multidict/yarl；在一个
完整环境上重跑还会主动卸载这些传递依赖。`==` 只能固定顶层版本，不能证明文件含完整闭包。
因此 `pip-requirements` 使用 `uv pip install -r`，以保留解析传递依赖的语义；代价是它不再
清理额外包，也永远不声称 frozen。严格复现走 `uv` provider + `uv.lock`。

## prelude：为什么需要一个「前置命令」概念

`uv sync` 会自建项目环境，而 `uv pip install` 在没有目标环境时不能把依赖装进
项目自己的 `.venv`。这个不对称如果藏进 runner 里隐式补一句
`uv venv`，那么 `--dry-run` 看不到它、freshness 哈希也不包含它。

所以 `RunPlan` 有 `prelude: Vec<Vec<String>>`：同一个程序、同一个 cwd、同一份 env，
按序先跑。它出现在打印出来的命令串里，因此也进入哈希——否则「先建环境再 install」与
「往已有环境里 install」会被哈希成同一件事。

prelude 必须**幂等**：`uv venv` 在环境已存在时 exit=2（`Failed to create virtual
environment`），于是第一次之后每次都会在到达 install 之前失败。用
`--allow-existing` 复用环境，避免每次重建并丢掉缓存。

## `[deps.<p>].dir` 曾经声明了却不生效

`dir` 一直在 schema 与文档里，但 provider 直接用了 `project.root`，配置被完全忽略。
一个**声明了却什么都不做的设置比没有这个设置更糟**：项目看起来配好了，命令却跑在别处。

现在两个 provider 共用 `effective_cwd`，并且 `dir` **按两种分隔符读取**——它来自被
提交的 `osdk.toml`，写它的机器不一定是读它的机器，而 `Path::components()` 只认宿主
自己的分隔符。该函数的测试两种写法都在所有平台上跑，没有 `#[cfg(windows)]`：
一旦加了 cfg，就等于声明另一半永不验证，而那正是缺陷的藏身处。

## 工具的获取是委派的

缺包管理器时，`deps` 调 `install_one_without_shims`——就是 `osdk install` 用的那条。
不另造一套的理由很直接：那条路径上已经有源选择、校验、attestation 与 CAS，
第二份实现要同样可靠就得把这些全抄一遍，而抄出来的那份必然先腐烂。

版本来源分两种角色：installer 的版本可以被清单的 `packageManager` 钉住，
runtime 的不行，所以后者取自 `[tools]`，再退到「本机已装的哪个」。

`--no-install-tools` 划的界是**获取**而不是**使用**：已经装好的照常用，
缺的则报错并给出该跑的命令。CI 需要这个区分——工具应当来自一次被审阅过的显式
`osdk install`，而不是某次运行顺手取到的另一个版本。

## PATH 是前置而非追加

`run_plan` 把解析出的 bin 目录**插到 PATH 最前面**。这不是风格问题：npm 与 pnpm
本身是 node 脚本，依赖的生命周期钩子也会直接调 `node`，若 PATH 上先出现另一个
node，安装就会在 osdk 没有选定的运行时下进行——而且一切看起来正常。

程序查找先搜 installer 自己的目录，再搜全部。后一步是必需的：npm 随 node 发布，
住在 node 的 bin 目录里而不是自己的。

`RunPlan` 另存一个不带平台后缀的规范程序名。实际执行仍按候选列表查找
`bun.exe` / `bun`、`cargo.exe` / `cargo` 等文件，但打印、新鲜度哈希和
`osdk.lock` 的 `run` 都只使用 `bun`、`cargo` 这样的规范名。否则在 macOS 生成的
lock 也会因为候选顺序写进 `.exe`，并让同一份依赖计划在不同平台产生无意义的 diff。

## 记录只发生在成功之后

`record` 在命令成功返回后才调用，顺序是承重的。把它挪到执行前不会让当次运行变得
正常——当次照样响亮地失败——但**下一次**会对着一个从未被填充的目录报告「已是最新」，
于是一次可见的失败变成一棵静默损坏的工作树。

`osdk.lock` 的 `native_lock` 段记的是**安装后**磁盘上的那个文件的摘要，
所以它描述的是实际被消费的东西，而不是原本打算消费的东西。第一次安装时
lockfile 还不存在，该段因此缺席；lockfile 生成后的下一次运行才补上，
同时命令也从 `npm install` 转成 `npm ci`。

## 发现是 fail-closed 的

`discover()` 从当前目录向上逐层找，最近者胜，**不向下递归**——
盲扫子目录会在 monorepo 里把无关的包全都卷进来。

manifest 存在但不是常规文件、或解析失败，一律报错而不是跳过。
静默走过一个坏 `package.json` 的结果是「装了错的项目或什么都没装，
却报告成功」。

`select_installer()` 的优先级与 `npm_tools.rs` 既有的
`select_automatic_installer` 保持一致：声明 → 现存 lock → 唯一有效 provider。
两处矛盾（声明与 lock 归属不符、同生态双 lock）都报出具体文件名后拒绝执行。

`catalog::owned_in` 会拿到该目录所属原生 workspace 的 provider。判定归属之前，
成员里属于同一生态、但不是 workspace 自身安装器的 lockfile 会从
`DetectedProject` 上摘下，记为 `IgnoredLock`，CLI 在 `--explain` 下以 `note:`
输出。豁免只限成员，因为只有成员的安装发生在别处（workspace 根）且安装器根本不读这个
文件：workspace 根不是它自己的成员，根上的双锁仍然冲突；成员里与 workspace 同一安装器
的 lockfile 仍按「成员独立锁文件」报错。

同一个成员身份也用来打破平局：成员既无声明、也没有剩下的 lockfile，而多个已启用
provider 都匹配它的清单时，选 workspace 的安装器。这不会改变任何原本能成功的结果：
共享 workspace 本来就要求每个成员都归它的安装器（`catalog` 的成员数校验，pnpm 还有
显式的「conflicting package manager」校验），所以另一种结果只能是一个改配置也解决
不了的「ambiguous providers」报错。

## trust 分三档

遵循 `trust.rs` 自己写下的哲学：一条依赖声明不会执行发布者没随包发出的东西，
所以声明本身不该进门禁——「每加一个包都要重新批准却什么都没教会用户」。

| 情形 | 是否需要批准 | 理由 |
| --- | --- | --- |
| `[deps.pnpm]`、`sources`、`outputs`、`auto`、`dir`、`depends` | 不需要 | 默认禁脚本，只是声明装什么 |
| `registries` | 需要，`WeakensVerification` | 改了字节来源，**不是**因为执行代码 |
| `env` 里形如 `*_REGISTRY` / `*REGISTRY_SERVER` / `*_INDEX_URL` / `*_DEFAULT_INDEX` / 含 `:REGISTRY` 的变量 | 需要，`WeakensVerification` | 与上一行等效，不能漏 |
| `allow_build_from_source` | 需要，`ExecutesCode` | 真的在本机执行任意代码 |
| 自定义 provider 的 `run` | 需要，`ExecutesCode` | 任意命令，且 `auto` 会自动触发 |

第三行是实现过程中补上的一个**真实漏洞**：第一版只查 provider 的直接 key，
于是 `index` 要批准、而 `env = { NPM_CONFIG_REGISTRY = "…" }` 达到同样的重定向
却完全免审。一个写法要批准、另一个绕过去，等于没有门禁。

判据用**后缀**而不是前缀。前缀匹配过宽的代价被记在仓库 AGENTS.md 里
（`UV_INDEX_` 会把 `index_strategy`、`NPM_CONFIG_FUND` 一类无关设置扫进来），
而且这个方向的损害是**不可见**的——多一次无谓的批准提示，或者某个功能被静默关掉。
所以两个方向都有测试：该命中的命中，不该命中的不命中。

`deps` 的 trust 要求**不影响工具分派**。`affects_tool_dispatch` 里
`deps` 与 `sys`、`task`、`models` 同列返回 `false`。
否则一个只是声明了 provider 的项目会连 `cargo --version` 都跑不了——
`[sys.pkg]` 踩过的正是这个坑。

## Cargo 工作区锁归属

内置 Cargo 项目在规划阶段从拉取命令的工作目录运行
`cargo metadata --no-deps --format-version 1 --offline`。查询直接使用已安装或已链接
工具链里的 Cargo。osdk 从拉取命令合并后的环境提取 Cargo 配置所需的变量。
`CARGO_HOME` 为空时，查询使用有效的 `HOME`（Windows 上是 `USERPROFILE`），
定位该目录下的 `.cargo`。锁路径覆盖按 Cargo 的规则，从拉取环境中查找大小写完全匹配的
`CARGO_RESOLVER_LOCKFILE_PATH`。

Cargo 返回工作区根和成员清单。osdk 按规范化路径确认成员资格。默认锁在工作区根的
`Cargo.lock`，独立 crate 的目录本身就是工作区根。
计划的执行目录与 `osdk.lock` 归属都在原项目。工作区根可以不单独声明 osdk deps。
查询失败时，冻结错误会说明探测失败。Cargo 不可用时，本地锁可以产生暂定的冻结计划。
实际运行会在安装互斥锁内准备 Rust，用准备好的 Cargo 重新规划后再拉取。暂定计划不会
复用新鲜度缓存。Cargo 和本地锁均不可用时，成员的冻结计划需要先安装或链接 Rust。
试运行阶段只查询工具链目录里的 Cargo。若实跑解析到共享 bin 中的 rustup 代理，
重新规划和拉取共用同一个可执行文件，并通过 `RUSTUP_TOOLCHAIN` 传入 osdk 选中的
工具链名。只读查询会关闭 rustup 自动安装，
`--no-install-tools` 也会在拉取时关闭它。代理无法完成只读查询时，
已有本地锁的项目仍执行 `cargo fetch --locked`，此次不使用新鲜度缓存。

osdk 按 Cargo 配置的优先级解析锁路径，包含工作目录的祖先配置、`CARGO_HOME`
和引入的配置。Cargo 1.97 起可通过 `resolver.lockfile-path` 或
`CARGO_RESOLVER_LOCKFILE_PATH` 显式指定工作区的锁，成员目录也可以作为锁的位置。
指定的文件名必须是 `Cargo.lock`。Cargo 在配置路径的父目录打开该文件，
因此带尾分隔符的配置也会跟踪同一锁文件。实际生效的锁、
Cargo 配置、根清单和成员清单同时参与规划、安装锁内复查和成功记录的新鲜度判定。
如果 metadata 给出的路径依赖超出成员清单覆盖范围，或 Cargo 配置使用了可能引入本地
依赖的覆盖项，osdk 会执行 `fetch --locked`，由 Cargo 校验。Cargo 已确认工作区归属，
而 osdk 无法确定实际锁路径时，`--frozen` 同样会跳过缓存并执行 `fetch --locked`。
所选项目自成工作区且有本地锁时，普通 `deps` 也会保留 `--locked`，由 Cargo 校验。
Cargo 的 `sources = []` 关闭新鲜度判定。

## npm 工作区锁归属

npm 成员没有自己的 npm 锁时，原生 npm 会用最近的、在 `package.json` 的
`workspaces` 里声明了它的祖先的根锁。osdk 在规划阶段静态解析这条链：从成员目录向上，
停在配置 `osdk.toml` 所在目录，找到第一个声明了该成员的祖先即停。`workspaces` 支持
数组和 `{ "packages": [...] }` 两种写法。npm 先按声明顺序把模式串折叠成最终的包含
集合和排除集合，再用包含集合展开目录：奇数个 `!` 前缀的条目进入排除集合；后面的
包含模式只有在其**字符串**匹配某条排除 glob 时才撤销那条排除，否则排除保留。所以
`['packages/*', '!packages/b', 'packages/?']` 里的 `b` 仍被排除——`packages/?` 与
`packages/b` 是两个不同的字符串，不会把 `b` 加回来。目录匹配复用 pnpm/uv 的
`matcher` / `expand` / `check_boundary`，不另写目录扫描。整个判定不起进程，所以 `--dry-run` 和 `--no-install-tools` 与实跑
得到同一个结论。祖先清单存在但解析失败时报错并指出文件，不静默跳过——跳过会把它
错误地接到更外层的锁上。没被任何祖先声明过的子目录不借用祖先锁；成员自己带锁时
保留自己的锁。项目检测和祖先查找都按 npm 的顺序先找 `npm-shrinkwrap.json`，再找
`package-lock.json`。两者并存时，指纹、锁记录和校验都用第一份非零字节文件。
只有空文件的目录仍归 npm 管，不能用空文件通过冻结检查，也不会借用祖先锁。

归属只决定“哪把锁有效”，不决定“装什么”：命令、cwd、安装范围和 `osdk.lock` 里的
manifest 仍是成员的。单选借锁成员时，`npm ci` 在成员目录显式传 `--workspace=.`、
`--workspaces=true` 和 `--include-workspace-root=false`。npm 会用环境或 `.npmrc`
里的设置覆盖从工作目录推断的默认成员，显式参数能保住所选范围。合并时换成各成员的
相对路径。选中根时执行根命令，先拒绝可能缩小安装范围的环境或 `.npmrc` 筛选。
组内比较设置和计算共享执行指纹时略过这些范围参数。根锁被移走时冻结检查报错，同时写出成员目录和查过的
workspace 根；非冻结时降级为 `npm install`，提示会创建或更新锁。

这条归属接在 Cargo 已有的 `NativeLockOwner` 通道上，按 provider 分派。新鲜度输入是
成员清单、根清单和根锁。内置命令将默认输入里的两种 npm 锁换成实际使用的锁路径。
自定义 `run` 不推断归属，默认跟踪项目目录里存在的两种 npm 锁。`node_modules` 必需产物和 `--verify` 读的
`node_modules/.package-lock.json` 收据都定位到归属根，因为 npm 把安装提升到根。
`osdk.lock` 的成员条目记成员 manifest 加根锁相对 `osdk.lock` 的路径（如
`../../package-lock.json`）、kind 和 sha256，不写 workspace coverage；只有确实无法
相对表达时才回退到绝对路径。校验时按当前归属确定锁路径，再和记录的摘要比较。
即使原来的相对路径仍指向有效根锁，成员新增自己的锁后也会校验该成员的锁。
若成员离开工作区且没有自己的锁，校验会报告缺锁。发现期的判据（`detect_in`、双锁冲突、
pnpm 成员其他安装器锁豁免）不变：祖先锁只进入规划期，不会让成员变成“自己有锁”。

没有子工作区的独立项目传 `--workspaces=false`，避免 npm 自行上探。嵌套根不能直接
整根安装，因为 npm 会跳到外层。合选内层成员时，从一个成员目录传相对路径。
npm 即使只安装一个成员也可能清空其他成员的 `node_modules`。共享安装按目录顺序
取得根和自带锁成员的安装锁，检查独立收据，再执行命令。冲突的选项在调度前就会拒绝。
默认产物跟踪包含曾经出现的 `node_modules/.package-lock.json`，只剩空目录时会重装。

从工作区根执行安装时，npm 仍可能跳到配置上界之外。授权后先用同一可执行文件和环境
运行离线、禁脚本的 `npm prefix`，要求只返回当前根的绝对路径。失败、路径不符或超时
时不清空旧安装证据。超时取配置值与 15 秒中较短者。列举、预览、校验与缓存命中均不探测。
旧版安装记录无法证明实际范围，升级后首次使用会重装。

多个成员共用一个归属根的 `node_modules`，而 `npm ci` 会整体替换它。归属根因此保存
**一轮安装证据**：这一轮实际执行过的成员（相对归属根、以 `/` 分隔）、每个成员的
输入指纹和这次实际使用的执行配置。单成员安装只记该成员；根安装只记 `.`（根自己）；
同一次调用选中多个成员时合并成一条带 `--workspace=<成员>` 的 `npm ci`，按实际执行的
计划记录每个成员，不逐个执行互相清空的安装。判断新鲜度要求当前成员出现在证据里、
输入指纹一致、执行配置一致，三者缺一不可。根这一轮只记 `.`，所以装了根**不会**让
某个成员变新鲜，上一轮成员的指纹也不会被根范围复活。只有路径、没有成员指纹的旧缓存
一律当作失效，下次选中就重装。升级前写入、完全没有这轮证据的缓存同样失效，根项目也
不例外：它的旧 provider 哈希可能仍然匹配，而共享的 `node_modules` 是成员范围的，所以
升级后第一次在根目录运行会重装一次并写入完整的一轮证据，之后才报已是最新。安装开始前
先清空证据；命令失败时保持无效，下次再选任何成员都会重新安装。

执行配置里包含 npm 实际生效的安装策略：继承的 `NODE_ENV`、`npm_config_omit` /
`production` / `include` / `only`，叠加 `[deps].env`，再按 npm 的覆盖顺序（环境变量
高于 `.npmrc`，`NODE_ENV=production` 只在没有显式 `omit` 时给出默认 `dev`）得出是否
省略 `devDependencies`。安装、归属根指纹和 `--verify` 用同一份策略，所以设置或取消
`NODE_ENV=production` 都会让上一轮失效并按新策略重装，不会把省略了开发依赖的旧树
当成已是最新。环境变量里的空值按 npm 自己的规则跳过（回落到 `.npmrc` 或默认），
`.npmrc` 里显式的 `omit=` 才是能压过 `NODE_ENV` 默认值的覆写。用户级 `.npmrc` 的
位置也取自这份有效环境：`[deps].env` 声明的 `npm_config_userconfig`、`npm_config_globalconfig`、`HOME` 或
`USERPROFILE` 会覆盖继承值，安装、归属根指纹和 `--verify` 因此读同一个配置文件。
Windows 上 `UserProfile` 和 `USERPROFILE` 表示同一变量，Unix 则区分大小写。
相对路径按 npm 子进程的工作目录解析（选中成员时是成员目录），读的就是 npm 实际读取
的文件。规划时就把相对值换成它从该目录落到的绝对路径，之后的同组比较、指纹、`--verify`
和实际执行都用这一个路径。否则继承的旧配置会让缺失的开发依赖在 `--verify` 里被当作
「本来就省略」。

`--verify` 遇到缓存缺失（搬迁后按旧绝对根找不到、或证据为空）时不只信根收据，而是
把所选成员声明的依赖按当前 workspace 锁解析到它自己的安装位置：从成员目录逐级向上，
取第一个 `<目录>/node_modules/<名字>` 在锁里命中的位置，再要求原生收据在同一位置有
记录、版本与锁一致，最后核对磁盘产物。依赖是 workspace 链接时没有版本可比，改为要求
收据记录与锁相同的链接目标，并读取磁盘上的 symlink 或 junction 实际落到的位置：链接被
改指向另一个仍然存在的成员时，链接路径是目录、锁定目标也存在，只有比对落点才能发现，
报错会同时写出期望目标和实际目标。两个成员依赖同名包的不同版本时，锁为它们记录
不同的位置，因此不会因为根目录存在同名目录就误判通过。搬迁到新路径的正确成员仍然
通过，依赖被移除、版本被兄弟成员的安装替换或成员被移除则报失败。缓存存在且明确只
覆盖别的成员时直接报告失败，不拿根收据掩盖。`auto` 前置仍只判新鲜度，不跑这条深度校验。

同一根下的成员协调接入既有的 `depends` 调度：合并后的命令要等所有被选成员的**外部**
前置步骤跑完才执行，成员之间的 `depends` 由这一条命令一并满足。这样某个 `depends`
步骤（例如先生成本地包文件）不会因为同根里排在它前面的另一个成员而提前触发安装。
根安装、单成员安装和多成员安装共用归属根的安装锁，两个终端分别安装不同成员时不会
并发替换同一个 `node_modules`。合并命令只有一套执行配置，所以规划期先比较同组成员
的计划与有效配置：构建脚本开关、环境、离线参数、源/工具选择、解析后的工具版本（例如
`.nvmrc` 指定的 Node）、`dir` 和超时任一不同就报错并要求统一，绝不把第一个成员的权限
或运行时套用到其余成员。环境按锚定后的值比较：两个成员写了同一个相对
`npm_config_userconfig`，却从各自目录落到不同文件时，合并命令无法同时满足两者，报错会
点名这两个文件；写法不同但落到同一文件的可以合并，根命令按绝对路径读取它。只有校验通过才执行，成功后每个成员才按实际执行的计划写入自己的
manifest、锁记录和成功指纹。

单项与协调组都由 `run_unit` 执行同一生命周期：预览或非共享缓存提前跳过、取得安装锁后
重判、准备工具与必要的 Cargo 重规划、失效旧 npm 证据、执行命令、成功后提交成员记录和
归属根证据。只有命令构造不同：单项保持自己的 cwd 和参数，npm 组在归属根追加选中的
workspace 参数。system 策略在锁前锁后都不复用成功缓存，也不写便携记录。

## auto 前置：只判新鲜度，绝不深扫

`auto` 默认 `true`，覆盖裸 `install` / `run` / `exec` 三个入口。这个默认值不是
随手选的，它依赖一个实测前提：新鲜度判定本身足够便宜到可以放在每条命令前面。

实测（.NET SHA256，blake3 更快，故为保守上界）：20KiB 的 lock 0.16ms，200KiB
0.39ms，2MiB 的巨型 monorepo lock 2.06ms。这些数字衡量哈希比对。
使用共享锁的 Cargo 成员仍会先执行上文的离线工作区查询。缓存命中后跳过安装和已装文件扫描。

由此划出一条硬线：**auto 前置永远不跑 `--verify`**。深度校验要逐条读包管理器的
收据（Python 的 `dist-info/RECORD` 逐文件 size/sha256，Node 的
`node_modules/.package-lock.json` 逐包 integrity），量级是秒。把秒级扫描放在每次
`osdk run` 前面，结果不会是「更安全」，而是用户把整个机制关掉。所以
`materialize_auto` 传 `verify: false`，`--verify` 保持显式。

这条约束一开始没有测试守着。变异测试把 `verify: true` 注进 auto 路径，整个套件
**全绿**——特性里最贵的那个承诺没有任何东西拦着它。为此把选项集从
`materialize_auto` 里抽成 `auto_options()`：它从「藏在一次调用里的字面量」变成
「一个测试能读的值」，四条断言（不 verify、不 force、只覆盖 auto、允许装工具）
各自能被对应变异打红。

三个安全阀集中在 `wants_auto_deps` 一处，而不是散在三个 match 臂里：

| 情况 | 为什么不触发 |
| --- | --- |
| `osdk install node@22` | 带 operand 是「装这个工具」，顺手重写项目依赖树是没人要求的副作用；与「显式 operand 跳过 lock replay」同一条理由 |
| `--no-deps` | 单次逃生口，三个入口都有 |
| `run --dry-run` | 这个标志的全部意义就是没有副作用 |

`auto = false` 只关自动触发，不影响显式 `osdk deps`——点名调用这个命令本身就是
授权。反过来说，`auto` 也不是 trust 事项：触发时机变了，装的东西没变危险，所以
分档仍按「默认不需要信任、自定义 index 归 `WeakensVerification`、放开源码构建归
`ExecutesCode`」，自定义 provider 的 `run` 依旧一律 `ExecutesCode`。

`DepsProviderEntry` 的 `Default` 是手写的而不是 derive 的，因为 derive 会给
`auto: false`，而字段的 serde 默认是 `true`。两者不一致时，「程序构造出来的
entry」与「从配置解析出来的 entry」含义不同，而这种分歧要等到某个测试构造了
entry、并据此对真实配置得出错误结论时才会暴露。

## 新鲜度

沿用 `tasks::freshness` 的形状：输入哈希写进
`<cache>/deps/<blake3前16位>.toml`，不写进项目。

哈希包含 `sources` 的内容**和实际命令串（含环境变量）**。
环境变量必须算进去，因为 yarn berry 靠 `YARN_ENABLE_SCRIPTS` 禁脚本——
不算的话，禁脚本与不禁脚本这两次材料完全不同的运行会哈希成同一个。

未声明 `sources`、或声明后匹配 0 个文件，一律不算 fresh。
`tasks/freshness.rs` 里记过这个空洞成立的陷阱：一个匹配不到任何文件的判据恒为真，
会把「什么都没检查」伪装成「没有变化」。

`pip-requirements` 与自定义 `uv` 命令还有一层隐式输入：requirements / 约束文件里
用 `-r`、`-c` 引用的其他文件。它们不在命令行参数里，但 uv 会读。新鲜度按「包含它的
文件所在目录」解析这些引用并递归纳入哈希，因此只改一层或几层嵌套文件都会变 stale。
`-`（stdin）、远程 URL 与 `${VAR}` 路径都无法在检查阶段确定内容：不读取 stdin、
不联网、也不展开变量，而是把引用闭包标为不完整、判定为 stale，并在 `--explain` 的
`tracked inputs incomplete` 里说明原因——宁可多跑一次安装，也不拿一份不完整的输入
清单声称「已是最新」。`file:` URI 同样需要按 URL 语法解析才能确定目标，而新鲜度不复刻
这套语法：任何 `file:` 引用（`file:/…`、`file:///…`、`localhost`、`%XX` 转义、相对路径
或非本地主机）都直接标为不完整，判定为 stale，由安装器每次实际执行，绝不会被当成项目
目录下的一个路径拼出 `file:/…` 的假文件。被引用的文件缺失仍进
哈希（零字节标记），读不出来则从哈希里剔除并标为不完整，避免整条命令变成 I/O 错误。
闭包用「每个命令行入口、每个 requirements/constraint 类别」各自的词法路径键去重来
收敛成环；入口文件本身也计入。不同命令行入口之间、requirements 与 constraint 之间
共享的文件会各计一次，所以上限是累计最多 64 次文件跟踪，而不是 64 个不同文件；
超过上限标为不完整并判 stale，不静默截断。读取仍保留原路径拼法，只有去重键做词法
归一化。`--explain` 的 `tracked inputs` 行列出这些派生输入（只列路径，不含内容）。

## lock 记录什么

`[deps.<provider>]` 段记的是「另一台机器复现同一次安装需要什么」：
installer 及其版本、驱动它的 runtime、manifest 路径与 sha256、
原生 lockfile 的 kind/path/sha256、实际命令、registry。

刻意**不记**的：绝对路径（那是某台机器的位置）、`node_modules` 的内容
（那是原生 lockfile 的职责，osdk 不维护第二份依赖图）、凭据。

写进 lock 的相对路径归一成 `/`，因为这个值会被提交、并在别的平台上读取。
读取侧用 `split(['/', '\\'])` 同时接受两种分隔符。

该段带 `skip_serializing_if`，空时完全不落盘，所以既有 lock 的字节不变、
旧二进制也不会因为多出一段而失败。读回路径有测试守着——
AGENTS.md 记过 pypi 曾经「只写不读」，导致重锁时静默覆盖 lock 里记录的承诺。

## 实测版本

2026-09-22 的 Windows x64 依赖安装与脚本开关试验使用 Node v22.23.2、
npm 10.9.8、pnpm 9.15.1 与 12.5.1、yarn 1.22.19 与 4.6.0（经 corepack 0.34.6）、
bun 1.4.2。

判定脚本是否真的执行，用的是「脚本往标记文件追加一行、然后读标记文件内容」，
不看退出码——退出码为 0 不能说明脚本没跑。

2026-11-27 的 pnpm L2 校验试验使用 Linux x86_64、Node v22.23.5、pnpm 9.15.1 与
10.34.2。两版从同一份 tarball 安装后分别验证了干净安装、等长文件改动和索引缺失。

`deps.<provider>.run` 现在也覆盖内置命令；推荐 argv 数组，例如 `run = ["pnpm", "install", "--offline"]`，保留参数边界。覆盖命令需要 trust，无法保证 frozen 或禁用脚本。`timeout = "5m"` 限制每条命令及其进程树；`outputs = []` 关闭输出跟踪。旧包源字段已移除，见统一包源指南。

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

pnpm、uv 原生 workspace 仅从显式声明的根展开，原生成员模式与排除规则决定成员范围，不自动合并无关嵌套项目。选择成员会明确说明扩大为一次共享根安装。uv workspace 使用 `uv sync --all-packages`，普通根 sync 不代表覆盖所有成员。共享选项（含 auto/disable、命令、索引）必须一致；冲突及成员独立锁文件（与 workspace 同一安装器，如成员里的 `pnpm-lock.yaml`）报错。成员里**其他安装器**的锁文件（如为单独 npm 部署保留的 `package-lock.json`）不参与归属判断：共享安装在根执行，pnpm 自身也会忽略它；osdk 不读不改该文件，只在 `--list --explain` 中以 `note:` 列出。成员既无 `packageManager` 声明、也无 workspace 安装器的锁文件时，即使同生态还启用了其他 provider（例如为仓库里另一个独立项目启用的 `[deps.npm]`），也归 workspace 安装器所有，不报歧义；workspace 之外的目录仍按原规则报歧义。成员自己的 `packageManager` 声明仍然生效，workspace 根与独立项目同目录双锁仍报错。freshness 包含 workspace 定义、成员路径与清单、共享锁、有效配置和已安装工具版本。成功的原生安装覆盖范围记录在缓存 deps 状态中；自定义覆盖命令的范围无法验证。同一 osdk 缓存内按项目串行安装和记录状态。原生递归模式需要目录前缀（`packages/**`），拒绝裸 `**`。npm 原生 workspace 不走这条共享安装：成员用最近的根锁做冻结安装，但命令仍在成员目录、按成员范围执行，见上文「npm 工作区锁归属」。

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

执行适配器位于 `package_sources.rs`；版本策略位于 `version/resolver.rs`。原生解析的来源无法确定时只报告候选，不把文件扫描顺序当作包管理器优先级。详见[包管理器](../guide/tools/package-managers.md)。

`extra_index` 历史：`e683830` 设计稿提出，`d7338bf` 加入 `DepsProviderEntry`，实际 CLI 曾用 `index.or_else(extra_index)` 把它误当默认源后备；`60597f6` 改为拒绝，`87a3b7b` 把拒绝移入 catalog。本次删除 schema、catalog 专用分支和 trust 旧键，保留历史研究稿作为快照。它从不属于 tools，也不是既有 registries 字段。
