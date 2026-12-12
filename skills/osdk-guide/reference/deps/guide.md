# `osdk deps`

从项目原生 manifest/lockfile 兑现完整应用依赖闭包；与安装包管理器本身的 `install`
分开。

```bash
osdk deps [PROVIDER_OR_ROOTED_ID...] [OPTIONS]
```

| 参数 | 语义 |
| --- | --- |
| `--list` | 只列当前配置根的 provider 与 freshness |
| `--all` | 与 `--list` 合用，包含 `[deps].roots` 子项目 |
| `--dry-run` | 展示命令与过期原因，不执行 |
| `--force` | 忽略 freshness |
| `--explain` | 逐 provider 展示 freshness 判据 |
| `--skip <PROVIDER>` | 可重复跳过 |
| `-F, --filter <PATTERN>` | 按子项目路径过滤；`*` 不跨 `/`，无命中报错 |
| `--no-install-tools` | 缺包管理器时失败，不自动安装；适合 CI |
| `--frozen` | 必须存在原生 lock 且执行不得改写它 |
| `--verify` | 根据包管理器 receipt 深查已安装环境漂移 |

```bash
osdk deps --list --all
osdk deps --dry-run --explain
osdk deps --frozen --no-install-tools
osdk deps npm
osdk deps //:npm
osdk deps //apps/api:uv
```

裸 provider 名选当前目录最近 root；`//:name` 指配置根；`//path:name` 精确选子项目。
无操作数会处理全部声明 root。声明、provider 字段与信任规则见
`reference/configuration/deps.md`。

Cargo 成员可单独选择，例如 `osdk deps //crates/demo:cargo --frozen --no-install-tools`。
osdk 用已安装或已链接的 Cargo 离线确认工作区归属，在成员目录执行
`cargo fetch --locked`。默认使用根 `Cargo.lock`，也支持 Cargo 1.97 起的
`resolver.lockfile-path` 和 `CARGO_RESOLVER_LOCKFILE_PATH`。若 `CARGO_HOME` 为空，
Cargo 从有效的 `HOME`（Windows 上是 `USERPROFILE`）下的 `.cargo` 读取配置。
`--dry-run` 展示计划，
`--list --all --explain` 展示根和实际生效的锁。成员目录的旧锁不影响归属。
被排除的 crate 可以使用自己的锁，未列入的 crate 由 Cargo 拒绝。已确定锁路径而文件缺失时，
冻结计划失败。锁路径未确定时，预览仍可显示 `cargo fetch --locked`，实际拉取由 Cargo
检查锁是否存在、是否过期。工作区外的路径依赖也由实际的冻结拉取校验。
独立 crate 已有本地锁时，即使无法确定实际锁路径，普通 `deps` 也保留 `--locked`。
Rust 尚未安装时，本地锁可以用于暂定预览。实际调用若允许安装工具，osdk 会先准备 Rust，
再用该工具链确认生效的锁。
共享 rustup 代理使用 osdk 选中的链接工具链执行冻结拉取，无需设置 rustup 默认工具链。
`--no-install-tools` 仍禁止获取工具。

`osdk deps pnpm --verify` 用于 pnpm 9（v3 store）和 pnpm 10（v10 store）的只读逐文件校验。
保留默认虚拟 store `node_modules/.pnpm`、`pnpm-lock.yaml` 和安装时使用的 store。
等长改动会报告文件路径和 SHA-512 差异。
索引缺失或无法读取时，命令会给出预期路径和 store 版本，并以非零状态退出。

成功安装后写入 `osdk.lock` 的 `run` 使用跨平台规范命令名（如 `bun`、`cargo`），
不会记录仅供 Windows 查找可执行文件使用的 `.exe` / `.cmd` 后缀。

原生启动器按宿主平台选择；Unix 不会执行安装包内的 `.exe`、`.cmd` 或 `.bat` 启动器。

`deps.<provider>.run` 现在也覆盖内置命令；推荐 argv 数组，例如 `run = ["pnpm", "install", "--offline"]`，保留参数边界。覆盖命令需要 trust，无法保证 frozen 或禁用脚本。覆盖命令调用包管理器时（如 `run = "pnpm install --frozen-lockfile --filter app"`）仍按 `registries` 与 `[settings.precedence]` 选源并注入，例外与内置命令相同：命令里的显式源参数（如 `--registry`）、`deps.env` 或进程环境中显式的源变量优先，osdk 不覆盖；程序不是包管理器时不注入。`timeout = "5m"` 限制每条命令及其进程树；`outputs = []` 关闭输出跟踪。旧 `index` / `extra_index` 已移除。请使用 `registries`；规则见 configuration/registries.md。

Python 的 `requirements.txt` 用 `-r`、`-c` 引用的本地文件也计入 freshness：只改被引用的 `requirements/base.txt` 或 `constraints.txt` 也会重装，不必把它们重复写进 `sources`。引用 `file:` URI、远程 URL、`${VAR}` 路径或标准输入（`-`）时不解析 URI、不联网、不展开变量、也不读取 stdin，判定为 stale，`--explain` 在 `tracked inputs incomplete` 说明原因；`--force` 仍可强制运行。自定义 `deps.<provider>.run` 里的 uv 命令带 `-r`/`-c` 时同样跟踪。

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

deps 命令自己注入所需工具的受管包缓存变量（如 pnpm 的 store、npm cache），默认保留用户已设的值，不依赖 shell 是否已激活；在 IDE、CI 或未激活的 shell 里运行结果与激活后一致。

可用 `osdk run deps-monorepo-live` 或 `python scripts/test-deps-monorepo.py --bin target/debug/osdk` 运行真实项目验证；使用临时状态与小 npm/Python 包，检查实际产物、共享覆盖、成员变化、继承、auto/禁用及锁/离线失败。子配置可以用显式 `disable = []` 替换继承的禁用列表。


显式配置 `tool_order=["system"]` 可使用受支持的已有 PATH/home 工具；默认不启用。显式版本及托管锁/frozen 仍保持权威。参见[system 配置、适配器和限制](../configuration/settings.md#system-执行来源)。
