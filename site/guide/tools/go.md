# Go 开发工具

osdk 通过 `go:` 命名空间安装 Go command package。它与裸 `go` runtime 相互独立：
`go@1.24.6` 选择编译工具链，而 `go:golang.org/x/tools/gopls@0.20.0` 使用该精确的
受管工具链构建并安装命令。

## 安装并选择工具

先选择受管 Go 版本线，再添加 command package：

```bash
osdk use go@1.24
osdk use go:golang.org/x/tools/gopls@0.20.0
eval "$(osdk activate bash)"
gopls version
```

也可以只安装和临时执行，不修改项目配置：

```bash
osdk install go@1.24.6 go:golang.org/x/tools/gopls@0.20.0
osdk exec --tool go@1.24.6 \
  --tool go:golang.org/x/tools/gopls@0.20.0 -- gopls version
```

每个 `go:` 工具都要求恰好一个受管 Go 请求。显式请求优先；否则 osdk 会注入当前项目或
配置中激活的 `go` 选择，先安装 runtime，再把解析后的精确版本绑定到工具。不会使用
`PATH` 中环境自带的 `go` 作为 provider。

需要用户级选择时，把 runtime 和工具都写入全局配置：

```bash
osdk use --global go@1.24
osdk use --global go:golang.org/x/tools/gopls@0.20.0
```

工具仍安装在 osdk 管理的指纹化根目录中；global 表示选择被写入用户配置与用户 lock，
而不是当前项目。

## 路径与 selector

subject 是规范的 module 或嵌套 command-package 路径：

```text
go:<module-or-command-path>[@SELECTOR]
```

module host 必须是小写 DNS 文本，后续路径大小写保持不变。空 component、`.`/`..`、
隐藏 component、空白、URL 语法，以及版本前导 `v` 都会被拒绝。支持精确语义版本（包括
规范预发布版本）、规范伪版本、`latest` 和数字前缀：

| 请求 | 选择结果 |
| --- | --- |
| `go:golang.org/x/tools/gopls` 或 `@latest` | Proxy 的 `@latest` 结果 |
| `go:golang.org/x/tools/gopls@0` | Proxy 列表中最新稳定的 `0.x` |
| `go:golang.org/x/tools/gopls@0.20` | 最新稳定的 `0.20.x` |
| `go:golang.org/x/tools/gopls@0.20.0` | 精确语义版本 |
| `go:example.com/acme/tool@0.0.0-20240801123456-0123456789ab` | 精确规范 Go 伪版本 |

对于嵌套 command path，osdk 从最长候选路径开始查找 module，并记录第一个被 proxy metadata
证明存在的 module root；完整 command path 仍传给 `go install`。所选 module 是否实际包含
该 command package，最终由 provider 安装阶段验证。

## 构建选项

两个公开选项都会参与安装身份：

| 选项 | 行为 |
| --- | --- |
| `tags` | 逗号分隔的 Go build tags；规范化、排序并去重 |
| `env` | 分号分隔、白名单约束的构建环境赋值 |

构建环境白名单包括 `CGO_ENABLED=0`、`GOAMD64`、`GO386`、`GOARM`、`GOMIPS`、
`GOMIPS64` 和有长度限制的 `GOEXPERIMENT`。`CGO_ENABLED=1` 会被拒绝，因为 osdk 尚未
选择并绑定 C compiler/linker 身份。`GOPROXY`、`GONOSUMDB`、`GOMODCACHE`、`GOCACHE`、
`GOBIN`、`PATH` 等凭据或网络/缓存覆盖不能通过该选项传入。

```bash
osdk use 'go:example.com/acme/tool[tags=netgo,env=CGO_ENABLED=0]@1.2.3'
```

## Proxy 选择

原生 `go install` 保留 `HTTP_PROXY`、`HTTPS_PROXY` 和 `NO_PROXY`（含小写形式），
以便沿用 osdk 元数据请求的网络路径。这些传输设置不会替换选中的 `GOPROXY`
模块来源，也不会取消构建环境隔离。

可以在环境变量里设置 `GOPROXY`、`GOPRIVATE` 或 `GONOPROXY`，也可以用
`go env -w` 保存这些设置。`go:` 会沿用它们查版本和安装，保留代理链的顺序、
逗号或竖线以及 `direct`、`off`。仅配置私有规则时，只对匹配模块直连；公开工具仍走默认代理链。
公开模块查版本不要求预先安装 Go。代理 URL 不得内嵌凭据。用原生源列出或锁定版本前，先安装受管 Go
运行时。锁记录模块和精确版本，不绑定本机源策略；修改 GOPROXY/GOPRIVATE 无需重新锁定。
已有且精确匹配的完整安装仍可离线复用。激活后仍可用 `GOPROXY=off go list -m`
或 `GOPROXY=https://proxy.example,direct osdk list-remote go:example.com/tool`
为单条命令指定代理策略。命令路径匹配生效的 `GONOPROXY` 规则时，查版本也只在规则
覆盖范围内尝试父模块。Go 默认使用 `GOPRIVATE` 作为 `GONOPROXY`，显式设置
`GONOPROXY=none` 则允许使用用户配置的代理。

未配置原生 Go 源时，内置候选为 `https://proxy.golang.org` 与 `https://goproxy.cn`。它们遵循通用的 `auto`、
`ordered` 和 pin 来源策略；auto 会先探测并缓存排序，再解析 metadata。精确版本仍通过
选中 proxy 的 `.info` endpoint 验证。

自定义 Go proxy 必须是规范的 HTTPS origin 或 path，不得包含凭据、query、fragment 或末尾
斜杠。存在 custom source 且未 pin 时只使用这些 candidate，避免把私有 module path 探测到
公开默认 proxy。自定义 source header 会被拒绝，因为后续原生 `go install` 无法维持 osdk
的逐请求凭据转发边界。全新解析会把选中的 proxy 放在首位，再把其余排序候选用 `|` 连接
成一次 `GOPROXY`；Go 会在任意下载错误后换下一个 proxy，而 osdk 不需要重复执行可能带
副作用的安装命令。lock 重放仍只使用记录的单一 proxy，避免把未记录的 source graph
伪装成可复现输入。

以上都属于 `go:<module>` 这类**包安装**路径。直接运行受管 `go`（`go build` /
`go test`）拉取依赖是另一条通道：`[sources.go]` 只决定 Go 工具链归档的下载来源，
模块下载由 go 命令自己按 `GOPROXY` 进行，因此镜像归档并不会让模块也走镜像。

没有原生源策略时，受管 go 会收到一份排好序的 `GOPROXY`，候选集在配置里用 `go-modules`
这个独立名字管理（默认为 `proxy.golang.org`、`goproxy.cn`、`mirrors.aliyun.com/goproxy`，
末尾追加 `direct`）。这里只做配置层排序、不做网络探测：这段代码在 shim 里每次命令
调用都会执行，一次探测往返会直接计入交互延迟；实时测速仍留在安装路径。

条目之间用 `|` 而非 `,` 连接。分隔符本身就是回退策略：逗号只在 404/410 时继续尝试
下一个，连接超时被视为终止错误，于是首个不可达的 proxy 就会让整条链失效 —— 而这
恰好是需要镜像的场景。逗号带来的 gatekeeper 语义（私有 proxy 返回 403 时停止查找，
避免把 module path 泄漏给下一个来源）在这里不适用，因为这组候选全是同一批公开模块
的公开镜像。受管 Go 会保留进程环境和 Go 环境文件中的代理与私有模块设置。

`go-modules` 不是 backend，因此进不了 registry；但它和 `self`（osdk 自身的发布下载）
一样携带 per-tool source 配置，所以 `canonical_source_tool` 显式放行它，`osdk source`
的 list / test / add / remove / pin / unpin 都可用。`source test` 探测的是
`<proxy>/golang.org/x/text/@v/list`：这个 module 小、长期存在、各镜像都有，且是公开
路径 —— 拿用户实际依赖去探测会把依赖信息泄漏给每个候选。`direct` 不是镜像、没有可测
端点，因此不参与排序，只作为 GOPROXY 末尾的兜底。

pin 在这里需要额外处理。通用路径是在探测之后再应用 pin，而这份列表在 shim 里被直接
消费、不做探测，所以 `module_proxy_sources` 自己把被 pin 的源移到首位；否则 pin 会被
写入配置、被报告为已设置，然后静默失效。移到首位而不是丢弃其余候选，是因为 GOPROXY
本身是回退列表：pin 表达「优先尝试」，丢掉其余会让单点不可达直接变成构建失败。

## 隔离与激活

one-sdk 仓库通过真实 Fish 与 PowerShell 7 测试 `env`/`exec` → 首次和重复 `hook-env`
→ `deactivate`，包括用户覆盖与 unset。PowerShell 开启 `Set-StrictMode -Version Latest`。
本地可执行 `osdk run go-proxy-powershell`；需 PowerShell 7，Linux 运行不代表原生 Windows。
同一场景也纳入 `osdk run windows-smoke` 的原生 Windows 矩阵。

osdk 在清空的环境中无 shell 执行一次 `go install <command>@v<version>`。它强制使用选中的
受管 `GOROOT`、分阶段 `GOBIN`、私有 home/GOPATH/temp、osdk 控制的共享 module/build cache、
`GOENV=off` 和 `GOTOOLCHAIN=local`。`GOSUMDB=off` 避免访问无关 checksum service，因此
source trust 由选中的 proxy 承担。

只有 stage 中 `bin` 下的普通可执行文件会发布；名称、大小和 SHA-256 都会记录。activation
和 shim 只暴露通过校验的命令。版本、tags、构建环境、proxy、module root、受管 Go 版本或
受管 runtime 内容任一不同，都会形成不同安装身份。

## 直接运行 `go install` 也受纳管

托管 `go install` 通过 `GOBIN` 写入 `data/global/go/bin`。相应托管 SDK 激活时该目录在 PATH 中。运行 `osdk reshim` 可发布这些应用，供项目外使用；应用 shim 不要求选择 Go 编译器。SDK 命令仍遵守工具链选择。

```bash
go install golang.org/x/tools/cmd/stringer@latest
osdk reshim
stringer -help
```

这与带 receipt 的 `go:` 流程不同。原生输出覆盖可能把程序放到 osdk 扫描目录之外，编译后的应用也可能依赖系统库。详见[全局安装边界](./package-managers#native-global-boundaries)。

## Lock 与离线行为

`osdk.lock` schema 4 只保存紧凑 native metadata：精确 Go runtime 版本、`version-only`
重放类型、选中的 proxy 和发现的 module root，同时保留公开的 `tags`/`env`，并要求同一
平台表中存在匹配的精确 `go` 条目。它不会把 `go.sum` 或完整传递 module graph 写入
`osdk.lock`。

因此，身份完全匹配的既有完整安装可以离线校验并复用；即使共享 Go cache 恰好含有部分
依赖，也不支持全新离线构建或修复。

固定 `go:<module>` 的源后，普通安装仍直接复用同源、版本及 runtime 匹配的完整安装，
无需重新查询 proxy。`osdk --offline install go:<module>@latest` 也可从已有安装选择版本，
无需 proxy metadata 缓存。已有高版本由其他 Go runtime 构建时，会复用当前 runtime
对应的最高匹配版本。同一 runtime 已有 1.9.0 和 1.10.0 时，`latest` 选择 1.10.0。
精确请求与锁回放只接受指定版本。换成不同源时会重新解析并安装。
项目锁回放仍要求 proxy 与 module root 匹配；本机只有其他来源或 module 的同版本安装时，
在线按锁安装，离线报缺少匹配安装。

## 生命周期命令

```bash
osdk current go:golang.org/x/tools/gopls
osdk list go:golang.org/x/tools/gopls
osdk list-remote go:golang.org/x/tools/gopls
osdk where go:golang.org/x/tools/gopls@0.20.0
osdk outdated go:golang.org/x/tools/gopls
osdk upgrade go:golang.org/x/tools/gopls
osdk --yes uninstall go:golang.org/x/tools/gopls@0.20.0
osdk reshim
```

切换或删除选中的 Go runtime 会使依赖它的 Go 工具无法复用。如果存在多个来源/runtime
身份不同但其余条件相同的安装，应通过 `osdk.lock` 选择精确身份，避免歧义激活。
`--global` 当前只改变选择/lock 作用域；`where --global` 与 `uninstall --global` 仍是 npm
专属操作。对于当前环境选中的 Go 工具，请使用普通的精确 `where`/`uninstall` 形式。

runtime 身份、stage、provider 和 lock schema 的细节见
[Go 开发工具实现](../../internals/go-tools)。

osdk 导出的代理链在 `env`、direnv/CI 环境和 exec/run/shim 子进程中带来源标记。嵌套运行 osdk 不会把该值当成用户原生 GOPROXY；显式命令级覆盖仍优先。

设置 `[settings.precedence] go = "osdk"` 可显式选择 osdk 源而不删除原生配置。工具源用 `[sources."go:<module>"]`，受管 Go 命令用 `[sources."go-modules"]`。

GOENV 文件不可读或指向目录时会警告并忽略，环境里的有效源设置仍生效；修正文件路径或设置 GOENV=off。

在 osdk env/exec 的代理导出后首次启用 hook，会保留其 osdk 来源；deactivate 恢复到未设置。用户自行覆盖或 unset 的 GOPROXY 仍保持用户操作结果。
