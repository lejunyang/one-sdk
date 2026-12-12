# `osdk source`

管理工具、模型 provider 和 osdk 自身的下载源。

| 子命令 | 参数 | 语义 |
| --- | --- | --- |
| `list <TOOL>` | 工具或特殊源名 | 列出候选及最近测速 |
| `test <TOOL>` | `--model <REPO>` 可选 | 立即探测并按速度展示；模型源需目标仓库 |
| `add <TOOL>` | `--id`、`--download-url` 必填；`--index-url`、`--forward-credentials` 可选 | 新增自定义源 |
| `remove <TOOL> <ID>` | — | 删除自定义源 |
| `pin <TOOL> <ID>` | — | 设为优先尝试源，不禁止回退 |
| `unpin <TOOL>` | — | 取消固定 |

```bash
osdk source list node
osdk source test huggingface --model Qwen/Qwen2.5-7B-Instruct
osdk source add cargo:ripgrep --id corp \
  --download-url https://mirror.example/index/ \
  --index-url sparse+https://mirror.example/index/
osdk source pin node tuna
osdk source unpin node
```

`cargo:`、`conda:`、`npm:` 的 `list`/`pin` 可管理所有有效 osdk 源，即使原生配置不受支持。
持久 pin 和一次性 `--source`（内置或自定义）优先于原生配置；这三类工具只使用显式
选定源。取消 pin 恢复原生选源。`test` 与安装使用同一有效候选与缓存指纹。
Cargo、Conda、合成项目 npm 工具，以及显式 pin 或 `--source` 的 Go 工具，已有同版本时也核对来源。同源快速复用，换源重新安装，旧记录缺少来源时重新验证。
切换失败保留原安装。

`go:` 的原生安装继承 `HTTP_PROXY`、`HTTPS_PROXY`、`NO_PROXY` 及其小写形式；
这些传输代理不改变已选择的 `GOPROXY` 模块来源。固定 Go 工具源后，同源的完整安装仍
可直接复用；`osdk --offline install go:<module>@latest` 无需 metadata cache。
已有多个版本绑定不同 Go runtime 时，只在当前 runtime 兼容的候选中按版本号选择最高版本；
精确请求与锁回放仍只接受指定版本。不同源不复用，仍需重新解析安装。项目锁回放保留锁中的 proxy/module 绑定；
只有异源或异 module 的同版本安装时，在线按锁安装，离线报缺少匹配安装。

特殊源名：`self`（自升级）和 `go-modules`（GOPROXY）。只有明确设置
`--forward-credentials` 才向自定义端点发送 provider 凭据。持久格式见
`reference/configuration/sources.md`；项目里的来源改写需要 trust。

probe 只对候选排序，不保证目标版本一定存在。osdk 直接下载归档、裸二进制或自升级
产物时，会对每个候选依次执行下载、checksum/attestation 校验、解包和必需文件检查；
任一步失败都会清理该候选并继续后备源。`--offline` 不会换源，但仍校验并解包缓存产物。
Zig 与 Gradle index 中的绝对产物 URL 会按发布相对路径重映射到排序后的 download URL；
Maven/Kotlin 也使用有效 source 列表，而不是固定只用内置首项。

委托型安装不会一概在命令失败后重跑：Cargo 会在选定 sparse index 前探测精确 crate
制品。配置原生源时，`pypi:` 使用单一 pip/uv 索引，`go:` 保留环境变量或
`go env -w` 保存的代理链和私有模块设置。激活后，命令前设置的 `GOPROXY`（含 `off`）会同时用于 `go:` 查版本及受管 `go`。私有命令的版本查询只在生效的 `GONOPROXY` 范围内尝试父模块。未配置原生源时，`pypi:` 探测实际项目页，
`go:` 把排序候选连成 `GOPROXY` 回退链。普通项目依赖命令可能已经执行 lifecycle script，因此
仍只运行一次。

Node 会合并所有可达版本 index；经典 CPython 会合并同一 release tag 的
`SHA256SUMS`；Java 会逐个查询 Foojay-compatible source 及其 checksum detail。这样
“通用探测正常但目标版本 metadata 缺失”也会继续后备源。

`npm:<package>` 的未锁定安装和 `osdk lock` graph-only 阶段会逐候选源重建隔离项目。明确
选源时只有一个候选。graph-only 固定禁用脚本。已有原生 lock 的 frozen 重放按锁定来源执行。

`pypi:` 没有原生索引时，忽略独立的 .netrc/NETRC/keyring 凭据配置，继续走默认源或显式 registries.python.urls。

不要将 osdk env/exec/run/shim 输出的 GOPROXY 再解释为用户原生源；osdk 会随代理链导出来源标记，用户显式覆盖仍生效。

全局 pypi 工具只发现 uv 用户/系统/显式文件，不发现项目目录。explicit 索引忽略；追加索引保留 PyPI 默认源。

无关 UV_OFFLINE/ENV_FILE/FIND_LINKS/NO_INDEX 不拦 pypi 源发现；UV_INDEX 可用 name=URL。

Go/PyPI 原生源发现遵守 settings.precedence 的 go/python 或 packages 继承；osdk 策略使用 sources/registries 声明，不要求清除原生文件。

空 PIP_EXTRA_INDEX_URL 可取消文件中的额外索引；不可读 GOENV 警告并忽略，不阻断 Go 命令。

python=osdk 时，pypi 查询和安装忽略继承的 pip/uv 追加索引，仅用 registries.python 选中的默认索引；非源运行变量保留。

未安装受管 uv 时，不把 uv 追加索引转成 pip。先安装 pypi:uv，或使用 registries.python.urls + python=osdk；单个默认 uv 索引可回退 pip。

osdk env/exec 后再启用hook，不把导出GOPROXY捕获为用户源；deactivate恢复未设置，用户覆盖仍生效。
仓库可用 `osdk run go-proxy-powershell`（需 pwsh7）实跑 StrictMode 的 env/exec→hook→恢复；Linux pwsh 不等同原生 Windows，Windows 同场景包含在 windows-smoke。Fish 回归在解释器存在时执行，CI Linux 安装 Fish。

命名UV_INDEX覆盖同名uv配置索引，旧地址从查版本和安装候选中移除；不同名索引保持顺序。

one-sdk Linux 工作树的真实源回归通过 `osdk run pypi-native-install -- --python /path/to/python3 --uv /path/to/uv` 执行，先 build，需 openssl 与真实 uv（CI 固定 0.13.1）。自定义构建目录另传 `--osdk`，可传 `--report` 保存请求/产物证据；独立 CI job 使用同一命名任务。
