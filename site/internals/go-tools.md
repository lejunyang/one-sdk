# Go 开发工具实现

本页描述用户侧 [Go 开发工具](../guide/tools/go) 背后的
`go:<module-or-command-path>` 动态 backend。Go package provider 与裸 `go` runtime
backend 明确分离。

## 规范身份与版本选择

中央 `GO_SCHEMA` 先校验 module/command path、selector、build tags 和白名单构建环境，
动态 registry 再创建 `GoPackageBackend`。host 必须为小写 DNS 文本；后续 path component
保留大小写，并拒绝 URL 分隔符、路径穿越、隐藏 component、控制字符与空白。selector
支持 `latest`、一到两段数字前缀、精确语义版本与规范 Go 伪版本。

若进程环境或 Go 用户环境文件配置了模块源，osdk 用受管 Go 的
`go list -m -json` 查版本，并把同一组白名单内的源设置传给 `go install`。
分隔符的回退语义、私有模块匹配和直连均由 Go 处理。激活时记录最近一次写入的 `GOPROXY`。查询、策略指纹和 shim 只有在当前值
与记录一致时才读取激活前的值或未设置状态。命令级覆盖会改变本次命令的源策略。每次原生 `go list -m` 都接收一个候选模块路径。
如果命令路径命中生效的免代理规则，候选只保留在最宽匹配前缀内的路径。查询失败或
返回空版本列表时，查询会在这个边界内结束。仅配置私有规则时，匹配模块委托 Go；
公开模块使用 osdk 默认代理 metadata。受管进程仍使用清空后的环境，不会加载整个 Go 环境文件或转发凭据。模块缓存
按原生策略指纹分开。

在仓库根目录运行 `osdk run go-private-proxy`，用 PATH 上的 Go 和回环代理验证
私有端报错、返回空版本列表，以及显式设置 `GONOPROXY=none` 时的请求路径。

未配置原生源时，`latest` 请求使用候选 module 的 `@latest` endpoint；前缀请求读取有界的 `@v/list`；
精确请求必须由匹配的 `.info` 响应证明。module proxy 转义遵循 Go 的大写字母 `!x` 规则。
嵌套 command 会优先尝试最长 module 候选，并在每个候选内按来源排序依次尝试，避免较短
module 因 proxy 更快而遮蔽实际存在的较长 module。

默认 proxy 是 `proxy.golang.org` 与 `goproxy.cn`。来源选择复用 osdk 的探测排名/cache 或
配置的 order/pin。版本列表最多 4 MiB，精确/latest metadata 最多 64 KiB，deadline 为 30 秒；
只有全部在线候选失败后才接受 stale metadata。Proxy 必须是无凭据、query、fragment 和末尾
斜杠的规范 HTTPS URL；loopback HTTP 仅供测试。配置 custom source 且未 pin 时，Go 解析会
刻意只保留这些 custom candidate，避免把私有 module path 探测到公开默认 proxy。自定义
header 会被拒绝，因为原生 provider 无法保持其 credential scope。

## 精确受管 Go 依赖

当 `go:` 请求没有显式 runtime 时，CLI 编排会注入当前激活/配置的裸 `go` 请求。该 runtime
先于依赖工具安装或解析，随后其精确版本会写入私有 request metadata。全局 `use` 读取用户级
Go 选择，不会误用更近的项目覆盖。

backend 要求完整的 osdk 受管 Go 根，并为构建关键 inventory 计算 `b3-go-v1:` 身份：
`VERSION`、可选 `go.env`、`bin`、`pkg`、`src` 以及可选 `lib`/`misc`。普通文件会被 hash；
symlink 只有在解析到该 runtime 或 osdk store 内时才允许。带锁、原子写入的 receipt 会在
有序 path/size/mtime/symlink-target inventory 不变时复用身份。这是面向 osdk 受管不可变
runtime 的性能 cache，不是 same-user 安全边界；能同时改写 payload bytes、timestamp 和 osdk
状态的进程不在威胁模型内。

## Provider 环境

安装会无 shell 地只调用一次精确受管 `go` executable，并使用空 stdin、1 小时 timeout、
stdout/stderr 各 1 MiB 上限。`CommandSpec::clear_env` 清除环境后，osdk 注入：

```text
HOME, USERPROFILE = <stage>/home
GOROOT             = <精确受管 Go 根>
GOBIN              = <stage>/bin
GOPATH             = <stage>/gopath
GOMODCACHE         = <cache>/pkg/go-mod
GOCACHE            = <cache>/pkg/go-build
GOENV              = off
GOTOOLCHAIN         = local
GOPROXY             = <首选 proxy>|<其余排序 proxy>...
GONOPROXY           = none
GONOSUMDB           = <发现的 module root>
GOSUMDB             = off
PATH                = <精确受管 Go bin> + 清理后的系统路径
TMPDIR, TEMP, TMP   = <stage>/tmp
GIT_TERMINAL_PROMPT = 0
```

命令为 `go install [-tags TAGS] <command-path>@v<exact-version>`。全新解析会把选中 proxy
放在首位，并用 `|` 追加同一次解析允许的其余候选；Go 因而可在任意下载错误后切换，而
osdk 仍只启动一次 provider，也不会附加 `direct`。lock 重放没有完整 source graph，故只
恢复记录的 proxy。关闭 checksum database 可避免独立网络/凭据边界，因此完整性委托给
这组已选择 proxy。`CGO_ENABLED=1` 会被拒绝，直到 osdk 能选择 C compiler/linker 并把其
身份纳入绑定。

Module/build cache 只在 osdk cache 根中共享；私有 home、GOPATH 与临时数据留在 stage 中，
发布前会删除。这些依赖 cache 都不会进入 osdk archive CAS。

## 发布与校验

`NativeToolLifecycle` 把规范 tool/version/platform、公开 `tags`/`env`、精确 Go 依赖及其
runtime 内容身份、所选 proxy、module root 与 command path 合成 `b3-v2:` install ID。
其锁覆盖候选校验、provider 执行与发布。

provider 成功后，osdk 删除私有 workspace，写入有界 `go-resolution.json`，拒绝 symlink 与
保留 metadata，枚举 `bin` 中的普通 executable 并记录其大小和 SHA-256，再写 native receipt、
动态 inventory，通过 no-replace rename 发布 sibling stage。相邻 metadata seal 绑定发布 metadata。
复用、activation、shim、`where`、list 和 uninstall 都复核相同身份、receipt、seal、binary 内容
与受管 Go 依赖。

显式固定源的快速复用由 Go backend 比较安装身份的 `proxy` 与选定源。两者使用相同的
规范 URL；原生发布的安装不依赖 archive artifact receipt。只有来源相符的安装参与本地
版本选择，包括无 metadata cache 的离线 `latest`。
请求尚未确定 proxy 与 module root 时，不构造精确安装身份，避免默认源覆盖已有安装的来源。
CLI 为每个候选保留独立的请求副本，只补齐缺少的 proxy 或 module root。先核对
每个候选的作用域、Go runtime 依赖和完整材料，再按版本号升序排列合格版本，
交给版本选择器；1.10.0 排在 1.9.0 之后，不使用安装目录的字典序。所选版本取回
对应候选及其独立选项，并再次验证安装目录与 manifest。这样，
由其他 runtime 构建的高版本不会遮挡当前 runtime 对应的低版本；精确 selector
仍只匹配指定版本。
锁回放携带的 proxy、module root 与重放类型保持原值；同版本的其他来源或 module 安装
不会被复用。复用结果保留所选安装的完整材料，使 `use` 写出的锁与已有安装一致。

## Lock schema 4

使用原生源时，`source` 记录可移植的 `native` 标记，不写本机策略指纹。旧 `native:<sha256>` 仍可读。在线回放保留模块与精确版本，使用当前机器的原生设置；没有原生设置时使用 osdk 的源候选。


Go 工具使用共享的类型化 `native` 子表：

```toml
schema = 4

[platforms.linux-x64.tools.go]
request = "1.24"
version = "1.24.6"

[platforms.linux-x64.tools."go:golang.org/x/tools/gopls"]
request = "0.20"
version = "0.20.0"
options = { tags = "netgo", env = "CGO_ENABLED=0" }

[platforms.linux-x64.tools."go:golang.org/x/tools/gopls".native]
runtime = "go"
runtime_version = "1.24.6"
replay = "version-only"
source = "https://proxy.golang.org"
module = "golang.org/x/tools/gopls"
```

读取时只有在 backend、精确版本、同平台匹配 Go 条目、proxy、module-root 前缀与 replay
类型均通过校验后，才把类型化字段恢复为私有选项。用户注入 `__osdk_*` 会被拒绝，这些 key
也不会进入公开 options 表。schema 1 到 3 无法表达该依赖，会拒绝 `go:` 条目。

`version-only` 是刻意如实描述：lock 只记录顶层解析与来源身份，不记录传递 module graph
或 source payload。因此全新离线安装与修复会在 provider 启动前失败；只有完整且身份精确
匹配的既有安装可离线复用。在线重放不会比较本机源策略指纹；来源差异不改变锁定的模块与版本。
离线复用仍会核验锁定的安装身份。

GoBackend.exec_env 与所有独立导出同时输出 OSDK_APPLIED_GOPROXY。original_env 在值仍等于标记时识别 osdk 输出，hook 则继续保留激活前快照。

hook 在清除 applied 标记前，为尚无快照且当前值等于osdk导出的GOPROXY捕获未设置状态；已有原始快照不改。恢复使用同一快照规则。
