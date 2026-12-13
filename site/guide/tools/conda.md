# Conda 开发工具

osdk 通过 `conda:` 命名空间从 conda 频道安装工具链与库。它面向的是那些
**不以单个归档发布**的东西：CUDA、LLVM/clang、以及大量 C/C++ 交叉编译组件。

::: tip 它和其他 backend 有什么本质不同
`github:` 和 `http:` 下载一个归档就完事。conda 包不是自包含的：`conda:clang`
在 linux-64 上只是一个 30 KB 的元包，真正的编译器散落在十几个依赖里。所以
安装一个 conda 包必须先**求解依赖闭包**——这是 osdk 里唯一需要 SAT 求解器的
backend。
:::

## 安装

```bash
osdk install conda:ripgrep
osdk exec --tool conda:ripgrep -- rg --version
```

或者固定到项目里：

```toml
[tools]
"conda:ripgrep" = "15.2.0"
```

安装时 osdk 会解析出完整闭包、逐包校验 sha256、解包进同一个 prefix，全部成功
后才原子地移动到位。中途失败不会留下一个"看起来装好了"的半成品目录。

## 频道

默认频道是 `conda-forge`。用 `channels` 选项指定其他频道：

```bash
osdk install "conda:cuda-nvcc[channels='nvidia,conda-forge']"
```

**顺序即优先级**，不是集合。写在前面的频道优先提供包，osdk 不会替你排序——
排序会静默改变你装到的 build。因此下面三者是三个不同的安装身份：

| 请求 | 结果 |
| --- | --- |
| `conda:cuda-nvcc` | 只从 `conda-forge` 解析 |
| `conda:cuda-nvcc[channels='nvidia,conda-forge']` | 优先 `nvidia`，缺的再从 `conda-forge` 补 |
| `conda:cuda-nvcc[channels='conda-forge,nvidia']` | 优先 `conda-forge`，可能得到不同的 build |

这不是理论差异。在 win-64 上实测，`cuda-nvcc` 在 `nvidia,conda-forge` 下解析
出 27 个包的闭包，在 `conda-forge` 单频道下是 26 个——两者会作为不同指纹的
prefix 并存，互不覆盖。

::: warning cuda-toolkit 在 Windows 上必须用 nvidia 频道
`cuda-toolkit` 在 conda-forge 上**没有 win-64 构建**。Windows 用户必须显式写
`channels='nvidia,conda-forge'`，否则求解会直接失败。这也是本 backend 从第一版
就支持多频道的原因——单频道设计根本无法表达这个需求。
:::

频道名只接受普通名字（`conda-forge`、`nvidia`、`bioconda`）。URL、路径穿越和
带空格的名字会被拒绝，因为频道名会成为下载 URL 的一部分。

## 使用 Conda 自定义频道

osdk 读取 `CONDARC`、`~/.condarc`、`~/.config/conda/condarc` 等 Conda 配置。
`channel_alias` 为普通频道名提供基础地址，`custom_channels` 可为指定频道配置
专用基础地址，`default_channels` 定义 `defaults` 下的频道。配置了
`default_channels` 而未选择频道时，会用 `defaults`。只有 `channel_alias`、
`default_channels` 或 `custom_channels` 才启用原生来源；文件里的 `channels` 不改变
osdk 工具安装，只有 `channels: [defaults]` 时仍使用 conda-forge 与原来的镜像。
普通频道未在 `custom_channels` 中定义且未配置 `channel_alias` 时，才会回退到
`https://conda.anaconda.org`。
`CONDA_CHANNEL_ALIAS`、`CONDA_DEFAULT_CHANNELS`、`CONDA_CUSTOM_CHANNELS` 的优先级高于文件；
原生来源启用后，`CONDA_CHANNELS`（逗号分隔）选择频道，工具的 `channels` 选项优先。
`default_channels` 列表合并去重，环境条目与后读文件优先；映射按频道名覆盖。
不支持的相关 `#!final` / `#!top` / `#!bottom` 指令会告警并采用普通优先级，
无关设置上的指令不影响安装。

版本查询、依赖求解和包下载都使用这个配置，失败时不会尝试 osdk 的公共镜像。
请使用匿名 HTTP(S) 地址。遇到带凭据的 URL、`custom_multichannels` 等
不支持的配置时，osdk 会提示并停止。也可以用 `osdk source add conda:<包名>`
添加自定义源，再用 `--source <id>` 或 `osdk source pin conda:<包名> <id>` 选择它。
内置与自定义 pin 都优先于原生配置；`source list` 不受原生配置限制，取消 pin 恢复原生来源。

## 镜像与加速

osdk 内置 anaconda.org 上游和三个国内镜像（TUNA、BFSU、NJU），用常规的
`osdk source` 命令管理：

```bash
osdk source list conda:clang
osdk source test conda:clang
osdk source pin conda:clang tuna
```

**默认优先上游，这是刻意的**，和延迟测量给出的结论相反。原因是只有上游提供
CEP-16 分片索引（sharded repodata），镜像只有整个 subdir 的 `repodata.json`。
在北京实测 `osdk lsr conda:clang`：

| 来源 | 耗时 | repodata 下载量 |
| --- | --- | --- |
| 上游（分片） | 1.8 s | 1.6 MB |
| 镜像（全量） | 27.6 s | 445.9 MB |

镜像的单字节吞吐确实更快（4.5 对 3.4 MB/s），但快 1.3 倍抵不过多下 278 倍的
数据。镜像留在列表里是作为上游不可达时的故障转移——repodata 请求或依赖求解失败时
会尝试下一个 base；求解得到的每个包文件也会把 URL 重映射到排序来源，并在下载或
SHA-256 校验失败时逐源回退。

如果你显式 `osdk source pin` 了某个镜像，osdk 会尊重你的选择，老实从镜像下载
全量 repodata。同一版本已经安装时，仍会核对它的频道来源；换源会安装新的 prefix，
同源可快速复用。旧安装缺少来源记录时会重新验证，切换失败保留旧 prefix。

## 版本

```bash
osdk lsr conda:clang        # 列出远端版本
osdk list conda:clang       # 列出已安装
```

conda 的版本号不是 semver（存在 `2024.06.1`、`1!1.2` 这类 epoch 形式），osdk
使用 conda 自己的版本序来排序和判断预发布，因此 `9.0.1` 排在 `10.0.0` 前面而
不是按字典序。

## 平台支持

| 平台 | conda subdir |
| --- | --- |
| Linux x64 | `linux-64` |
| Linux arm64 | `linux-aarch64` |
| macOS x64 | `osx-64` |
| macOS arm64 | `osx-arm64` |
| Windows x64 | `win-64` |
| Windows arm64 | `win-arm64` |

conda-forge 不构建任何 32 位目标，请求这些平台会得到明确报错，而不是一个空的
求解结果。

win-arm64 是较新的 subdir，覆盖面明显小于其他平台：`clang` 只有 22.1.8 起的
16 个构建，而 linux-64 有 123 个版本。某个包在这里没有构建时，求解会失败并列出
原因，而不是静默装上别的架构。

## 导出哪些命令

一个 conda prefix 装的是整个依赖闭包，所以它的 `bin` 目录里远不止你要的那个包。
`conda:clang` 会解出 16 个包，`bin` 里除了编译器还有 `xmllint`、`zstd` 和一堆 ICU
工具。

**默认只导出请求包自己安装的命令**，依据是 conda 在 `info/paths.json` 里记录的
文件清单。`conda:clang` 因此只导出 3 个：

```bash
osdk where --bins conda:clang
# ...\installs\conda\clang\23.1.1\b3-v2-c48200a0...
# published (3): clang, clang-cl, clang-cpp
# withheld (21): clang++-23, clang-23, derb, ..., xmllint, zstd
```

被挡下的命令仍然装在 prefix 里，只是不生成 shim、不进 PATH。需要某一个时，用
`expose` 把它加回来：

```bash
osdk config set shims.conda:clang.expose "xmllint"
osdk reshim
```

::: danger 不要用 `shims.include` 取回单个命令
`include` 是**对全体工具生效的白名单**：一旦非空，任何没被列出的名字都不生成
shim。用它取回一个命令，等于同时声明「其余工具都不要」——实测把 646 个 shim 变成
了 0，`cargo`、`go`、`node` 全部消失。

取回请用 `expose`（增量，只加不减），收窄某个工具请用 per-tool 的
`shims.<tool>.include`（作用域限定在该工具内）。详见
[控制哪些命令进 PATH](../basics/path-control)。
:::

元包分两种。`conda:mysql` 自身不拥有任何命令，但它直接依赖的 `mysql-server` 和
`mysql-client` 以 `mysql-` 开头，所以 `mysqld`、`mysql`、`mysqladmin` 默认发布，装完
即可直接调用。规则只看当前 solved 主包的直接 `depends`：不递归闭包、不按包名特判、
不扫描 prefix 文件名，`with` 额外包也不算资格来源。`conda:m2-base` 依赖的
`m2-coreutils` 不以 `m2-base-` 开头，不会因此发布。

没有同前缀子包的元包（如 `conda:m2-base`）自身只装几个文件、不拥有 prefix 里的任何
命令，所以默认一个 shim 都不生成，需要按需 `expose`：

```bash
osdk config set shims.conda:m2-base.expose "make,sh,bash,tr,awk"
osdk reshim
```

这样 `make` 可以直接调用，而没列出的 `ls`、`test` 不会盖住 Windows 同名命令。若这个
工具是用 `osdk use -g` 全局安装的，取回时给 `config set` 加 `-g`，否则写进项目配置
对全局安装不生效：

```bash
osdk config set -g shims.conda:m2-base.expose "make,sh,bash,tr,awk"
osdk reshim
```

请求包自己已经有命令时（`postgresql`、`ruff`）不会被扩展，行为与以前一致。

旧版本装的 `conda:mysql` 没有保存子包归属与主包直接依赖，无法原地补写。需要最小重装
一次，原有的 `expose` / `exclude` 配置会保留。

重装命令继承的是**当前生效**的 `[tools]` 条目：`@8.0.33` 只固定版本，不固定 `channels`
和 `with`。项目配置里的同名条目会覆盖全局条目，所以离开原作用域或换过一组安装选项时，
简写 `osdk install --force conda:mysql@8.0.33` 会装成另一个身份，原全局 prefix 的归属仍
是旧的。重装前先从原选择的 `[tools]` 条目（`osdk config path` 给出用户配置路径）或该
prefix 的 `.osdk-install.json` 里 `identity.material_options` 读出原来的 `channels` /
`with`，存在项目覆盖或一次性选项时显式带进请求：

```bash
osdk install --force "conda:mysql[channels='conda-forge',with='ruff']@8.0.33"
osdk reshim
```

省略某个字段只在**当前作用域的继承值同样缺失**时才成立。原安装没有 `with`、当前项目却
写了 `with = "jq"` 时，显式请求仍会继承 `jq`，装成的还是另一个身份。这种情况先离开带该
工具项目覆盖的目录（回到原选择的作用域，或任何不含该项目条目的目录）再重装。不要用
`with=''` 清空：空 `with` 会被配置校验当作笔误拒绝。

只有在默认频道、没有 `with`、当前作用域也没有覆盖该工具时，才可以直接写
`osdk install --force conda:mysql@8.0.33`。在原选择的作用域里执行重装，并在同一作用域
确认入口已发布并可直接运行：

```bash
osdk where --bins conda:mysql
mysqld --version
```

三个列表都支持 `*` 和 `?` 通配，`exclude` 最后生效，所以可以先放宽再收窄。这套规则
对所有 backend 通用，不是 conda 专有的。

`config set` 默认写入项目配置，加 `-g` 写入用户配置：

```bash
osdk config set -g shims.conda:clang.expose "xmllint"   # 对所有项目生效
osdk config get shims.conda:clang.expose                # 当前生效值
osdk config unset shims.conda:clang.expose              # 恢复默认
```

`shims` 设置不需要信任：它只决定哪些命令生成 shim，不执行任何代码。需要信任的键见
[哪些键需要信任](../config/trust#哪些键需要信任)。

::: tip 归属记录缺失与为空不是一回事
回读一个已安装 prefix 时，缺少 osdk 自己写的 `.osdk-conda-paths.json` 才算归属未知：
这时按旧策略导出整个 prefix 的命令，而不是一个都不导出——多几个命令可以再收窄。
安装时已匹配主包、但包内 `info/paths.json` 缺失或无法解析，是另一种情况：归属已知为
空（`Known(empty)`），包本身没有命令，元包按上面的直接子包规则处理，没有匹配子包就
保持空集，不会退回整个 prefix。记录存在但为空同样表示归属已知、没有命令。
:::

## 生命周期命令

```bash
osdk current conda:ripgrep
osdk where conda:ripgrep@15.2.0
osdk --yes uninstall conda:ripgrep@15.2.0
osdk reshim
```

求解、镜像选择、身份指纹与安装发布的实现细节见
[Conda 开发工具实现](../../internals/conda-tools)。
