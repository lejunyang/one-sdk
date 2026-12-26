# 诊断与安装校验

`osdk doctor` 报告环境状态。加上 `--verify` 可以检查安装清单和清单列出的文件。

普通 `doctor` 还会只读列出 Node 版本目录中的旧 npm 全局包（包名、版本、路径），
并指出共享 npm prefix 中的重复安装。使用输出中的 `node migrate-packages --from VERSION
--to-global` 先预览。用 `--keep-shared --package NAME` 保留共享版本，或用
`--package NAME` 选择 Node 版本替换共享版本。本地链接与别名包会标为
需从原始来源单独处理，不会建议按 registry 包迁移。原生或含安装脚本的包默认保留；共享迁移
可显式加 `--package NAME --allow-scripts`，预览后加 `--apply`。诊断本身不修改包或配置。

普通 `doctor` 还会只读检查已有全局 npm/pnpm 包的安装脚本策略与命令目标，包括 osdk 自己
安装的全局 `npm:` 工具。检查的 manager 与 shim 使用同一条路由：显式选中独立 npm/pnpm 或
`System` 来源时用该副本，否则用所选 Node 随附的 npm；已安装但未选中的 manager 只作为候选
单独标注。它列出声明了 `preinstall`/`install`/`postinstall` 却未被当前策略
放行的包、实际生效的配置位置，以及缺失或明显异常的 bin 目标。策略、脚本是否真的执行过、
当前产物是三类信息；历史执行记录通常未知，因此只报告当前能读到的事实。`doctor` 不修改
npmrc、不运行包脚本，也不因这些问题改变退出码；某个包或安装记录读不出来时只把该包标为
未知，其余检查继续。放行办法见
[npm 全局安装脚本](../tools/npm#全局安装脚本被拦时)。

中文诊断会完整显示状态、策略原因和配置来源，例如“不存在”“是以 .exe 命名的 shell 脚本”和“无法读取”；包名、参数及路径保留原文。

## 诊断

```text
osdk doctor
osdk doctor --verify
osdk doctor --verify --tool TOOL
osdk config path
osdk config list
osdk config get KEY [-g]
osdk source list TOOL
osdk registry test [MANAGER]
```

| 命令 | 输出 |
| --- | --- |
| `doctor` | 平台、data/store/install 目录、store 与 install 是否同文件系统、shim 路径及是否在 PATH、backend ID、代理状态 |
| `doctor --verify` | 还会核对安装清单里的工具名和版本，并重新哈希清单列出的文件 |
| `doctor --verify --tool` | 同样的检查但只针对单个工具；完整校验会读取每个字节，耗时数分钟 |
| `config path` | 配置目录、用户配置文件、当前项目配置 |
| `config list` | 部分最终设置与目录、registry、模型环境、tools、alias.tools |
| `source list` | 某 backend/provider 的来源与 pin；`doctor` 不列镜像 |
| `registry test` | npm-compatible Registry 的匿名探测与选择计划 |
| `container doctor` | Docker/containerd 只读选择，以及独立的 Buildx 报告 |

顶层 `doctor` 当前不直接打印 `link_mode`；使用 `config list` 查看。它与诊断原生容器
控制面的 `container doctor` 不同。

`doctor` 的代理行需要解释一下。osdk 的 HTTP 客户端只从环境变量读取代理
（`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`，大小写均可），**不读** Windows 设置里
的「系统代理」（那是浏览器等 WinINET 程序读的注册表项）。所以当你在 Windows 设置里
开了代理、却没有设置上述环境变量时，浏览器能上网而 osdk 超时——`doctor` 会明确报
「Windows 系统代理已开启，但 osdk 不会使用它」，并给出要设置的变量；设置了环境变量
则显示正在使用。osdk 只做诊断、不会擅自改用系统代理，因为那会改变流量去向。代理值中
若含账号密码会在输出前脱敏。

## 校验已安装文件

osdk 在下载时校验字节，但在重新检查之前，安装完成之后的变化没有任何环节会发现。会造成这种变化的
有三类：工具自己原地更新、手工改动、备份只恢复了一半或磁盘位翻转。这几种情况下 osdk 仍然报告
它当初安装的版本，实际运行的却是另一个二进制。

`osdk doctor --verify` 会核对 `.osdk-manifest.json` 中的 `tool` 和 `version`。
即使清单里的文件都完好，工具名或版本与实际安装不符也会单独列出。文件检查仍会继续，
两类差异会出现在同一份报告里。清单外新增的文件（如运行时缓存）不计入变化。

如果安装时用了 `link_mode = "symlink"`，请沿用当时的 store 绝对路径。普通文件的链接
必须直接指向该 store 下对应的对象，内容也要一致。指向别处的链接即使内容相同也会报告变化。
归档自带的符号链接仍按清单里记录的目标校验。

新安装的归档工具还会核对下载回执 `.osdk-artifact.json`。回执被改写、删除或换成链接时，
按报告中的工具名和版本运行 `osdk install --force 工具名@版本`。旧清单若没有登记回执，
报告中的「0 个发生变化」只涵盖已登记的内容。重装后才能核对回执。

如果目录被普通文件替换，清单里该目录下的文件会显示为缺失。若清单也记录了目录本身，
还会报告目录类型变化。校验会继续检查其余文件和其他安装。读取清单列出的文件时，
权限不足等错误仍会中断校验。

```text
osdk doctor --verify
```

```text
  正在校验已安装文件
  node@20.11.1 : 与 osdk 安装时的内容已不一致
    E:\osdk-data\data\installs\node\20.11.1
      node.exe: contents changed
  已检查 9 个安装，1 个发生变化
  重装即可恢复（普通 install 会跳过已存在的安装）：
    osdk install --force node@20.11.1
```

文件检查区分五类漂移：内容变化、文件缺失、文件类型变化（文件被换成链接，或反之）、链接指向已改变，
以及 zip 里的符号链接被解压成了普通文件（`symlink extracted as a plain file`）。最后一类是
osdk 0.0.9 及更早版本的解压缺陷：例如 Linux 上 Android NDK 的 `clang` 成了内容为 `clang-21` 的
文本文件。清单当时记录的就是这个坏文件，所以只能拿下载缓存里的原归档比对；归档已被清理时无法判断，
不会报告。同样的检查也在 `osdk install` 判断「已安装」时进行：发现这种安装会提示并自动重装，
不需要 `--force`。
早于清单机制的安装会被报告为无法校验，而不是默认通过。

这会读取每个文件，因此需要显式开启。普通 `osdk doctor` 仍是快速的环境检查，执行路径上也不做任何
哈希——运行工具的速度不受影响。

开销来自磁盘读取速度，而不是哈希计算。对 11.6 GB、32,463 个文件的完整校验实测约 4.5 分钟，
主要耗在两个 NDK 和一个系统镜像上。指定你实际怀疑的工具即可保持可用：

```text
osdk doctor --verify --tool node
```

`doctor --verify` 分别校验每个动态安装身份。新 PyPI 安装会原地记录文件哈希，不移动虚拟环境。旧安装需通过 `--force` 重装建立基线；字节码缓存不参与校验。

同样的检查用时不到 1 秒。`--tool` 必须与 `--verify` 一起使用，未知的名字会被拒绝，而不是
静默地什么都不检查。

### 修复发生漂移的安装

普通 `osdk install` 把已存在的安装视为已完成并立即返回，因此不会修复文件已被改动的安装。
`--force` 会覆盖重装：

```text
osdk install --force node@20.11.1
```

`--force` 只强制重装明确指定的版本，依赖不会跟着强制重装。

对 Node 这类固定归档工具，osdk 会先准备好新版本的文件。下载源不可用、缓存缺失、校验或解包失败时，
原安装仍在。替换期间命令可能暂时不可用。若安装后处理报错，osdk 会尝试恢复原目录。
若恢复失败，错误中会给出备份位置。osdk 不检查归档里的每个命令能否运行。

硬链接和直接指向 CAS 对象的符号链接都会共享文件内容。通过任一种链接原地修改文件，
都可能损坏存储对象，影响其他版本。安装时，osdk 会先校验对象的哈希再复用。

在 Unix 上，osdk 会先校验替换副本，再换入存储目录。若所有者或所属组会改变，
或沿用旧权限会让替换副本比源文件多出读写权限，修复会失败，损坏的对象会留在原处。

恢复原安装目录不会撤销已经完成的 CAS 修复。即使后续安装步骤失败，旧目录中
直接指向该对象的符号链接也可能读到修复后的内容。已有硬链接仍指向损坏的文件。

请再次运行 `osdk doctor --verify`，对仍受影响的版本逐一用 `--force` 重装。不要手动删除共享对象。

### 它不做什么

校验是一次快照，不是一项策略。它只能告诉你某个安装与 osdk 当初放进去的内容不再一致，无法判断这次
改动是正当的自更新还是恶意替换——因为在文件系统层面两者完全相同。会自更新的工具在每次更新后都会持续
报告漂移；对这类工具，`--force` 会重装 osdk 所锁定的版本，而这正是锁定版本的意义。

osdk 更新托管 npm 的默认 prefix 时只更新原本完好的 `npmrc` 记录。如果 `npmrc` 是安装时
创建的 store 链接，osdk 会先核对目标和内容，再用独立文件替换链接，保留共享对象。
已有修改和其他安装文件损坏仍会被报告。旧安装若留下错误基线，请用 `--force` 重装。

System npm/pnpm 使用其实际原生全局目录和恢复后的环境，不将该策略用于 osdk 共享目录中的包。npm 的 prefix 读取命令行、环境及有效 npmrc；pnpm 使用 PNPM_HOME 或显式 global-dir。目录无法确定时，诊断给出 prefix/global-dir 查询位置。

npm 12 全局安装没有原生锁文件。`doctor` 会复用 npm shim 在安装时核实的来源；缺少记录或安装文件已变化时，显示来源未知并给出查证位置。
