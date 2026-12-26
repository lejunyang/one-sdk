# `osdk deps`

从项目原生 manifest/lockfile 兑现完整应用依赖闭包；与安装包管理器本身的 `install`
分开。

没有 `[deps]` 时只列清单和候选，能确认唯一提供者时才建议配置。Node 项目需有精确的
`packageManager` 声明或唯一的原生锁文件。声明无效或锁有冲突时提示核对，仍成功退出。
同目录有 `pyproject.toml` 和 `requirements.txt` 时，有 `uv.lock` 只建议 uv，无锁时不作建议。
建议适用于清单所在目录。上层配置需将子项目目录列入 `[deps].roots`。
被 `deps.disable` 禁用的提供者仍列为候选，不建议启用。启用提供者后再用
`osdk deps --dry-run --explain` 验证计划。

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

npm 工作区成员在锁的归属上同理，但安装范围不扩大：成员没有自己的
npm 锁时，使用最近的、在祖先 `package.json` 的 `workspaces` 里声明了它的
根锁。成员和根都先找 `npm-shrinkwrap.json`，再找 `package-lock.json`。跳过零字节文件，
成员只有空锁时冻结检查失败。无子工作区的独立项目用 `--workspaces=false` 就地安装。
先装共享工作区，再单独安装自带锁成员。两者混选会报错。重装工作区前先移走含独立收据的
成员 `node_modules`。嵌套根不能整根安装时，改选内层成员或解除外层工作区声明。
工作区根安装前会离线执行 `npm prefix` 确认实际根目录。预览不执行这个检查。
单选借锁成员时，在成员目录执行 `npm ci`，用 `--workspace=.` 指定范围，优先于环境变量
或 `.npmrc` 的成员选择。选中整个工作区时，先取消 npm 环境变量和 `.npmrc` 中的
`workspace`、`workspaces` 筛选。判定在规划期静态解析祖先清单，不起进程，
`--dry-run` 与 `--no-install-tools` 结论一致；`workspaces` 支持数组和 `{ "packages": [...] }`，
`!` 为排除，搜索上界是配置 `osdk.toml` 所在目录。成员自己带锁时用自己的锁；没被任何
祖先 `workspaces` 声明的子目录不借用祖先锁；祖先清单解析失败时报错并指出文件。根锁被
移走后冻结检查报错并写出成员目录与查过的根。`node_modules` 产物和 `--verify` 的收据按
归属根查找，`osdk.lock` 记成员 manifest 加有效锁的路径、kind 和 sha256。锁从根切换到成员时，
`--verify` 会拿当前成员锁与记录的摘要比较。退出工作区后没有本地锁时，校验会报缺锁。
同一次选中同一根下的多个成员时合并成一条带 `--workspace=<成员>` 的 `npm ci`，只保留所选范围；
成功状态按归属根记录这一轮实际安装的成员、各自的输入指纹和执行配置，三者都一致才算最新；
根安装只记 `.`，不会复活成员的旧指纹，缺指纹或没有这轮证据的旧缓存按过期处理（根项目
也一样，升级后第一次在根目录运行会重装一次）。执行配置包含 npm 实际生效的
omit 策略（继承的 `NODE_ENV`、`npm_config_omit`/`production`/`include`/`only` 叠加 `[deps].env`
和 `.npmrc`，按 npm 的覆盖顺序得出是否省略 `devDependencies`；用户级 `.npmrc` 的位置也按这份
有效环境解析，`[deps].env` 的 `npm_config_userconfig`、`npm_config_globalconfig`、`HOME` 或 `USERPROFILE` 会覆盖继承值。
Windows 上 `UserProfile` 与 `USERPROFILE` 同名，Unix 上区分大小写。相对路径按 npm
子进程的工作目录解析并换成绝对路径；同一次选中的多个成员写了同一个相对值却落到不同文件时，
合并安装报错并点名这两个文件，落到同一文件则可以合并），所以设置或取消
`NODE_ENV=production` 都会重装，不会把省略了开发依赖的旧树当成最新。`--verify` 在缓存缺失（如
项目搬迁）时按当前锁把成员依赖解析到它自己的安装位置（从成员目录向上取第一个
`<目录>/node_modules/<名字>`），再对照收据版本和磁盘产物，不再只信根收据；同名不同版本的
两个成员因此各查各的位置。合并后的命令
仍按 `depends` 调度，等所有被选成员的外部前置步骤跑完才执行。合并命令只有一套设置，所以
同组成员必须配置相同的构建脚本权限、环境、源/工具、解析后的工具版本（如 `.nvmrc`
指定的 Node）、`dir` 与超时；冲突时报错要求统一配置，不会把某个成员的构建脚本权限或
运行时套用到其他成员。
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

用 `osdk run deps-monorepo-live` 验证小型 npm 和 Python 项目。任务先运行 `deps-monorepo-selftest`，
检查退出码、环境隔离、URL 脱敏、超时记录和进程树清理。随后检查安装产物、工作区覆盖范围、
成员变更、配置继承、自动安装、禁用规则，以及锁定和离线模式下的失败场景。
子配置可用 `disable = []` 清空继承的禁用列表。

如需保留每条命令的记录，运行
`python scripts/test-deps-monorepo.py --bin target/debug/osdk --record-dir <目录>`。
子进程使用独立的状态和缓存目录，不继承外部的索引、代理或工具链设置。
日志会隐藏 URL 中的凭据和敏感查询参数。


显式配置 `tool_order=["system"]` 可使用受支持的已有 PATH/home 工具；默认不启用。显式版本及托管锁/frozen 仍保持权威。参见[system 配置、适配器和限制](../configuration/settings.md#system-执行来源)。
