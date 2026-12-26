# `[deps]`

声明项目应用依赖 provider；它不同于 `[tools]`：后者安装包管理器，前者让包管理器读取
`package.json`、`pyproject.toml`、`requirements.txt`、`go.mod` 等并兑现项目依赖。

```toml
[deps]
disable = ["yarn"]
roots = ["apps/*", "packages/*"]

[deps.pnpm]
auto = true
sources = ["package.json", "pnpm-lock.yaml"]
outputs = ["node_modules/.package-lock.json"]
run = "pnpm install --frozen-lockfile"
env = { NODE_ENV = "development" }
dir = "."
depends = ["proto"]
timeout = "5m"
registries.npm.default = "https://registry.example/"
allow_build_from_source = false
```

- 空 `[deps.<provider>]` 即启用内置 provider，`auto` 默认 true。
- `disable` 可覆盖更低层配置，但不卸载已有依赖。
- `roots` 显式列出 monorepo 子项目；不做无界递归发现。
- `sources` 替换默认输入。`outputs = []` 显式关闭输出跟踪。
- 自定义 `[deps.npm].run` 默认跟踪项目里的 `package.json`、`npm-shrinkwrap.json`
  和 `package-lock.json`。若命令读取别处的锁，在 `sources` 中列出全部输入。
- `registries` 改变来源，需要 trust；`allow_build_from_source = true`
  允许运行构建或生命周期脚本，需要更强的 ExecutesCode trust。
- provider 对象拒绝未知字段，拼写错误不会静默忽略。

支持的 provider 包括 `npm`、`pnpm`、`yarn`、`bun`、`deno`、`go`、`cargo`、`uv`、
`pip-requirements`。如果 Node 项目的 `packageManager` 指定了不支持的管理器，归属错误只标出文件和字段，不回显原值，也不生成配置建议。

普通 requirements 文件不是完整 lock，不能与 `--frozen` 组合。
Python `requirements.txt` 中由 `-r`、`-c` 引用的本地文件自动计入 freshness，不必在
`sources` 中重复声明；`file:` URI、远程 URL、`${VAR}` 路径或标准输入（`-`）无法离线跟踪，判定为 stale，
`--explain` 在 `tracked inputs incomplete` 说明原因。

`deps.<provider>.run` 现在也覆盖内置命令；推荐 argv 数组，例如 `run = ["pnpm", "install", "--offline"]`，保留参数边界。覆盖命令需要 trust，无法保证 frozen 或禁用脚本。覆盖命令调用包管理器时（如 `run = "pnpm install --frozen-lockfile --filter app"`）仍按 `registries` 与 `[settings.precedence]` 选源并注入，例外与内置命令相同：命令里的显式源参数（如 `--registry`）、`deps.env` 或进程环境中显式的源变量优先，osdk 不覆盖；程序不是包管理器时不注入。`timeout = "5m"` 限制每条命令及其进程树；`outputs = []` 关闭输出跟踪。旧 `index` / `extra_index` 已移除。请使用 `registries`；规则见 configuration/registries.md。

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

pnpm、uv 原生 workspace 仅从显式声明的根展开，原生成员模式与排除规则决定成员范围，不自动合并无关嵌套项目。选择成员会明确说明扩大为一次共享根安装。uv workspace 使用 `uv sync --all-packages`，普通根 sync 不代表覆盖所有成员。共享选项（含 auto/disable、命令、索引）必须一致；冲突及成员独立锁文件（与 workspace 同一安装器，如成员里的 `pnpm-lock.yaml`）报错。成员里**其他安装器**的锁文件（如为单独 npm 部署保留的 `package-lock.json`）不参与归属判断：共享安装在根执行，pnpm 自身也会忽略它；osdk 不读不改该文件，只在 `--list --explain` 中以 `note:` 列出。成员既无 `packageManager` 声明、也无 workspace 安装器的锁文件时，即使同生态还启用了其他 provider（例如为仓库里另一个独立项目启用的 `[deps.npm]`），也归 workspace 安装器所有，不报歧义；workspace 之外的目录仍按原规则报歧义。成员自己的 `packageManager` 声明仍然生效，workspace 根与独立项目同目录双锁仍报错。freshness 包含 workspace 定义、成员路径与清单、共享锁、有效配置和已安装工具版本。成功的原生安装覆盖范围记录在缓存 deps 状态中；自定义覆盖命令的范围无法验证。同一 osdk 缓存内按项目串行安装和记录状态。原生递归模式需要目录前缀（`packages/**`），拒绝裸 `**`。npm 原生 workspace 不走这条共享安装：成员用最近的、在祖先 `workspaces` 里声明了它的根 `package-lock.json` 做冻结安装，但仍在成员目录按成员范围执行，不扩大成整个工作区；成员自己带锁时用自己的锁，未被任何祖先声明的目录不借用祖先锁。祖先搜索只在有效配置目录及其内部进行；根锁在该目录上方时，在工作区根目录的配置里声明成员。同一次选中同一根下的多个成员时合并成一条带 `--workspace=<成员>` 的 `npm ci`，只保留所选范围；成功状态按归属根记录这一轮实际安装的成员、各自的输入指纹和执行配置，三者都一致才算最新；根安装只记 `.`，不会复活成员的旧指纹，缺指纹的旧缓存按过期处理；执行配置含 npm 实际生效的 omit 策略（继承的 `NODE_ENV`、`npm_config_omit`/`production`/`include`/`only` 叠加 `[deps].env` 与 `.npmrc`），设置或取消 `NODE_ENV=production` 都会让上一轮失效并重装；`--verify` 在缓存缺失（如项目搬迁）时按当前锁和成员自己声明的依赖核对，不再只信根收据。合并命令只有一套执行配置，同组成员的构建脚本权限（`allow_build_from_source`）、env、离线参数、源/工具选择、解析后的工具版本（如 `.nvmrc` 指定的 Node）、`dir` 与超时任一不同都会报错并要求统一，不会把首成员的设置套用到其余成员。

显式继承：子项目 `osdk.toml` 可设置 `extends = "../../osdk.toml"`。目录嵌套不会自动继承。优先级为 CLI/环境变量、子文件字段、显式继承的祖先字段、用户配置、默认值。映射按键合并（包括 env），标量与列表替换，`false`、`[]` 都是有效覆盖。继承的依赖 sources/outputs/dir 与任务 dir/file 路径属于声明它的文件。发现 roots/projects 留在根目录，已发现的子配置不能重定义整个目录。继承子项目以根项目声明为默认，显式 provider 字段优先；独立子配置自行声明 provider。根/子目录调用依赖使用同一目录与有效 provider/工具选项。继承链中每个可执行或改变来源的配置都单独检查信任，信任子文件不代表信任父文件。自身循环、非祖先引用及越过仓库边界均报错。`[task].roots` 仍单独负责聚合；继承的 runner 默认值转换到具体子任务。

迁移：显式 `sources`/`outputs` 路径统一属于声明它的配置文件，根配置声明子项目时需要项目路径前缀（如 `sources = ["apps/api/package.json"]`）；内置默认路径仍属于识别的项目。`sources = []` 去掉默认输入，无法证明 freshness；pnpm 和 uv 的共享安装仍保留必需的成员与锁输入。自动准备工具会应用子项目工具选项和来源设置；共享 workspace 要求有效工具上下文一致。

Cargo 成员可从根配置用 `[deps].roots` 单独声明，启用 `[deps.cargo]` 即可。
Cargo 决定成员归属。若还没有可用的 Cargo，本地锁可用于暂定预览。允许安装工具的实际调用
会先准备 Rust，再用该工具链的 Cargo 确认锁归属。确认的成员在成员目录拉取，默认使用工作区根锁，
也支持 Cargo 1.97 起通过 `resolver.lockfile-path` 或 `CARGO_RESOLVER_LOCKFILE_PATH`
指定的锁。若 `CARGO_HOME` 为空，配置从有效的 `HOME`（Windows 上是 `USERPROFILE`）
下的 `.cargo` 读取。已知锁路径缺少文件时，osdk 拒绝冻结计划。锁路径未确定时，冻结预览
仍可显示 `cargo fetch --locked`，实际拉取由 Cargo 校验。新鲜度依据实际生效的锁、
Cargo 配置、根清单及成员清单。
Cargo 由共享 rustup 代理提供时，代理使用 osdk 为该项目选中的工具链。
工作区外的路径依赖会触发实际的冻结拉取。独立 crate 已有本地锁时，即使无法确定
实际锁路径，普通 `deps` 也会运行 `cargo fetch --locked`，由 Cargo 校验。
Cargo 的 `sources = []` 会关闭新鲜度判定。

裸 `depends` 名称限定同项目或共享 workspace 内的 provider；跨安装单元使用 `//path:provider`。依赖顺序不会隐式启用未选择的 provider。共享成员的包管理器版本声明冲突会报错。
