# `osdk doctor`

诊断目录、下载源、文件系统链接能力、shim、代理和已安装内容。

```bash
osdk doctor [--verify] [--tool TOOL]
```

| 参数 | 语义 |
| --- | --- |
| `--verify` | 核对安装清单的工具名和版本，再重新哈希清单列出的文件，可能较慢 |
| `--tool <TOOL>` | 只验证一个工具；要求同时给 `--verify` |

```bash
osdk doctor
osdk doctor --verify --tool node
```

若 `.osdk-manifest.json` 的 `tool` 或 `version` 与安装不符，即使文件完好也会报告漂移。
按报告中的安装名和版本运行 `osdk install --force <tool>@<version>` 重建，别用清单里的错误值。
目录被普通文件替换时，清单中的子文件会报缺失，已登记的目录会报类型变化。
读取清单列出的文件时，权限不足等错误会中断校验。未登记的新增文件不计入变化。
只运行 reshim 无法修复漂移。清单已登记的 `.osdk-artifact.json` 也会核对。
旧安装若未登记回执，即使报告没有变化也无法确认回执内容。

`symlink` 模式请沿用原 store 的绝对路径。普通文件的链接须直接指向该 store 中对应的对象，
内容也须匹配。改指别处的同内容文件仍会报告类型变化。归档自带的链接按记录的目标校验。

`symlink extracted as a plain file`
是 osdk 0.0.9 及更早版本把 zip 符号链接解压成普通文件的遗留（需下载缓存中仍有原归档才能检出）；
普通 `osdk install` 遇到这种安装也会自动重装。代理诊断会
对凭据脱敏。实际 link mode 来自 `[settings].link_mode` 与当前文件系统能力。

动态工具按实际安装身份目录分别验证，包括同版本的多份安装。新 PyPI 安装原地记录完整性基线；旧安装若没有清单，必须 `install --force` 重装，不能把 checked 0 当作通过。字节码缓存不参与校验。

新的 Go/Cargo、npm、HTTP、GitHub 和 Conda 动态安装也会在发布前记录完整性清单。旧安装若没有基线，必须重装；校验不会用可能已被改动的文件自动补造基线。

普通诊断还会列出各 Node 版本目录中的旧 npm 全局包、精确版本和路径，以及共享 npm
prefix 内的重复包。可先用 `node migrate-packages --from VERSION --to-global` 预览，
用 `--keep-shared --package NAME` 保留共享版本并清理旧副本，或用 `--package NAME`
选择 Node 版本替换共享版本。`--apply` 才执行。本地链接和别名包会提示从原始来源
单独处理，不会建议按 registry 包迁移。原生或含安装脚本的包默认保留；共享迁移可显式选择
`--package NAME --allow-scripts`，预览后加 `--apply`。doctor 本身不迁移或删包。

pnpm 11 原生全局许可读取 `<PNPM_HOME>/global/v11/pnpm-workspace.yaml` 的
`allowBuilds`，CLI `--allow-build` 覆盖同名键，匹配的拒绝规则优先。不要拿调用项目或
XDG `config.yaml` 中的 `allowBuilds` 代替全局规则。pnpm 11 的本地压缩包要用该安装组
`pnpm-lock.yaml` 中的完整 `包名@file:路径`，只放行包名无效。配置或规则不明时按未知处理。
同一个 pnpm 全局安装组的目录别名只报告一次，不同版本与安装别名仍分别检查。

普通诊断还会只读检查已有全局 npm/pnpm 包的安装脚本策略和命令目标，包括 osdk 自己安装的
全局 `npm:` 工具。检查的 manager 与 shim 路由一致：显式选中独立 npm/pnpm 或 `System` 来源时
用该副本，否则用所选 Node 随附的 npm；已安装但未选中的 manager 只作为候选单独标注。
输出会指出声明了 `preinstall`/`install`/`postinstall` 却未被当前策略
放行的包、策略来自哪个配置文件、以及缺失或明显异常的 bin 目标。脚本是否真的执行过通常
未知，因此只报告当前能读到的事实，不会因为声明了脚本就断言安装失败。修复时按实际 npm
版本使用带重装目标的完整命令 `npm install -g --allow-scripts=PKG PKG@VERSION`（用户级持久化用
`npm config set allow-scripts=PKG --location=user`）；本地路径、链接或别名的包只在原安装命令上
添加对应的 `--allow-scripts=<来源>`（本地 tarball/目录用其 `file:` 路径，别名用真实包名）。
来源未知时，先从原安装命令、可用的原生锁或 prefix 下的 `.osdk-script-sources.json` 核实许可身份，再在原命令上添加许可参数后重装。
npm shim 的有效全局模式优先级依次为 CLI、环境、用户、全局和 builtin 配置；用户 npmrc 的 `global=true` 同样触发安装后诊断和来源记录，显式 `--no-global` 保留本地安装。
npm 12 全局安装不保存锁文件。经 osdk shim 安装时，osdk 核对归档与 npm 缓存的来源，并保存绑定当前安装文件的诊断记录；doctor 复用该记录。文件变化、重装或记录缺失后，来源重新核实，证据不足就报未知。许可按已核实的来源匹配，不按包自报的名字。项目级 `npm approve-scripts` 不适用
于 `-g`。osdk 自有的 `osdk use -g` 安装不读取用户 npmrc，需要放行时用
`-o allow_builds=true`。doctor 不修改 npmrc、不运行包脚本，也不因这些发现改变退出码。

托管 npm 默认 prefix 刷新时只维护原本完好的 `npmrc` 记录。若安装时创建了 store 链接，
osdk 先核对目标和内容，再用独立文件替换链接。已有修改、缺失或错误的基线不会自动修复。
旧安装若因默认 prefix 刷新留下错误的 `npmrc` 记录，用 `--force` 重装。

System npm/pnpm 的全局包按实际原生 prefix、PNPM_HOME/global-dir 检查，与 osdk 共享目录分开。目录未知时沿提示查询，不把 System 策略套到托管包。显式 pin 缺失不会选最新已安装副本；候选 manager 单独标注。
