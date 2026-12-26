# 工具请求与 backend 选项

多数工具命令接受 `<tool>[@<version>]`。先确认是固定 backend 还是动态命名空间，
再决定版本选择子与 `-o KEY=VALUE`。

## 固定 backend

`node`、`npm`、`pnpm`、`yarn`、`go`、`python`、`java`、`maven`、`gradle`、
`kotlin`、`rust`、`deno`、`bun`、`zig`，以及：

- `android-ndk`
- `android-platform-tools`
- `android-build-tools`
- `android-cmdline-tools`
- `android-cmake`
- `android-platforms`
- `android-emulator`
- `android-sources`
- `android-system-images`

## 动态命名空间

| 形式 | 示例 | 关键选项 |
| --- | --- | --- |
| `npm:<package>` | `npm:prettier@3`、`npm:@antfu/ni` | `installer=npm\|pnpm`、`allow_builds=a,b` |
| `cargo:<crate>` | `cargo:ripgrep@14` | `features=a,b`、`default-features=false`、`locked=true`、`bin=`；需要 `osdk trust`（编译会运行 `build.rs`） |
| `cargo:<https-git-url>` | `cargo:https://github.com/o/r.git@tag:v1` | `crate=`、`bin=`，及上一行的构建选项 |
| `go:<module-or-command>` | `go:golang.org/x/tools/gopls@0.20.0` | `tags=`、`env=K=V,...` |
| `conda:<package>` | `conda:cuda-toolkit@12.8` | `channels=`、`with=` |
| `pypi:<project>` | `pypi:httpie@3` | `extras=a,b`、`allow_builds=true`（默认只装 wheel；打开即允许构建 sdist，需要 `osdk trust`） |
| `github:owner/repo` | `github:sharkdp/fd@10` | `asset-regex=` / `asset-template=`、`os=` / `arch=` / `libc=`、`bin=` / `bins=`、`rename=`、`strip-components=` |
| `http:https://...{version}` | 直接 HTTPS 制品，单文件最多 4 GiB，归档声明展开量最多 2 GiB | `sha256=`、`kind=file\|zip\|tar.gz\|tar.xz`、`bin=` / `bins=`、`subdir=`、`rename=`、`strip-components=` |

动态工具名作为 TOML 键时要加引号：

```toml
[tools]
"npm:prettier" = "3"
"go:golang.org/x/tools/gopls" = { version = "0.20.0", tags = "tools" }
```

GitHub 归档已有 `bin/tool.exe` 时，可直接选 `bin=bin/tool.exe`。若要发布归档中的另一个
`dist/tool.exe`，用 `bin=dist/tool.exe` 和 `rename=mytool.exe` 避开冲突。`bins=` 的多个输出不能重名。

`conda:<package>` 自己没有任何命令时（元包），默认发布它一层直接依赖中包名以
`<package>-` 开头的子包所拥有的命令：`conda:mysql@8.0` 因此提供 `mysqld`、`mysql`、
`mysqladmin`。只看当前 solved 主包的 `depends`，不递归闭包、不按包名特判、不扫描
prefix 文件名；`m2-base` → `m2-coreutils` 不匹配，仍不默认发布。请求包自己已有命令时
（`postgresql`、`ruff`）不扩展。

旧 prefix 没有保存这份信息，需要最小重装一次。重装继承当前生效的 `[tools]` 条目：
`@版本` 只固定版本，不固定 `channels` / `with`，项目同名条目会覆盖全局条目。重装前
从原选择的 `[tools]` 条目或该 prefix 的 `.osdk-install.json` `identity.material_options`
读出原选项，存在项目覆盖或一次性选项时显式带进请求，例如
`osdk install --force "conda:mysql[channels='conda-forge',with='ruff']@8.0.33"`。

省略字段只在当前作用域的继承值同样缺失时才成立。原安装没有 `with`、当前项目写了
`with = "jq"` 时，显式请求仍会继承 `jq`，装成的还是另一个身份；先离开带该工具项目覆盖
的目录（回到原选择作用域，或任何不含该项目条目的目录）再重装。不要用 `with=''` 清空，
空 `with` 会被配置校验拒绝。

只有在默认频道、没有 `with`、当前作用域也没有覆盖该工具时，才可以直接用
`osdk install --force conda:mysql@8.0.33`。在原选择的作用域里执行重装，验证
`osdk where --bins` 和实际入口。

## 版本选择子

- `@20`：版本前缀/约束，解析为满足条件的最高版本。
- `@=20.11.1`：精确版本，不漂移。
- `@latest`：最新稳定版。
- Git 来源可用 `tag:<ref>`、`branch:<ref>`、`rev:<40位提交>`。
- Rust 的 `stable` / `beta` / `nightly` 是浮动 channel；要可复现，使用明确版本或
  带日期 nightly 并写入 `osdk.lock`。

## 选项落盘

CLI 的 `-o KEY=VALUE` 对本次列出的所有工具生效；持久写法是结构化 `[tools]` 条目：

```toml
[tools]
rust = { version = "1.98.0", profile = "minimal", components = "rustfmt,clippy" }
java = { version = "21", distribution = "zulu", package-type = "jdk" }
```

Java 的 `distribution` 同时决定安装与选择：非 Temurin 安装目录带发行版前缀
（`zulu-21.0.5+11`），`java = "temurin-21"` 不会选中版本号更高的 Zulu。

不要把 lock 内部的 replay metadata 当作公开 `-o` 选项；未知或私有选项会被拒绝。

`install` / `use` / `lock` 的动态请求先合并重复 `-o key=value` 再验证必需选项，例如 HTTP 的 `sha256`；相同键由 `-o` 覆盖内联选项。

Cargo Git selector 的编码路径会使用独立私有构建目录；无需为此传入链接器覆盖选项，
selector 和安装身份保持不变。
