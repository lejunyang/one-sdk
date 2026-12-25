# `osdk where`

打印一个工具请求解析到的安装目录。

```bash
osdk where <TOOL[@VERSION]> [-g|--global] [--bins]
```

| 参数 | 语义 |
| --- | --- |
| `<TOOL>` | 工具名或带版本请求。用 `rust@local-dev` 查链接工具链的完整登记名 |
| `-g, --global` | 从用户全局 npm 动态包作用域解析；其他 backend 不支持 |
| `--bins` | 同时列出发布的命令及因冲突/策略被保留的命令 |

Rust 的 `@latest` 有专门规则：存在名为 `latest` 的登记时优先查询该登记；不存在时，
`where rust@latest` 像裸 `rust` 一样查看当前目录的选择，而不是固定查询 `stable`。

```bash
osdk where node
osdk where node@20.11.1 --bins
osdk where -g npm:prettier --bins
osdk where conda:mysql --bins
```

`--bins` 的取回提示用 per-tool `osdk config set shims.<tool>.expose "<command>"`，不要
用对全体工具生效的全局 `shims.include`。提示按选中该版本的配置作用域给出命令：用户
全局配置里的选择写成 `osdk config set -g shims.<tool>.expose ...`，项目配置里的选择
保持项目写法（不加 `-g`）。`where -g` 只对 npm 动态包有意义，不是判断作用域的依据。
对 `conda:` 闭包，示例优先选与请求包同前缀的 withheld 命令；没有时保留 `<command>`
占位，不会举 `c_rehash` 这类无关依赖的命令。元包自身没有命令、但直接依赖里有包名以
`<package>-` 开头的子包时，这些子包的命令已经默认发布（如 `conda:mysql` → `mysqld` /
`mysql` / `mysqladmin`），因此取回提示主要出现在 `m2-base` 这类没有同前缀子包的元包上。

只读查询。若要判断当前选择用 `current`；若要重新生成入口用 `reshim`。若脚本要在
卸载前核对 Rust 目标，请在 `where` 和 `uninstall` 中都使用实际工具链名。没有同名
登记时，`uninstall rust@latest` 按 `stable` 在已安装登记中定位（等价工具链名如
`stable-gnu` 也会命中），与 `where rust@latest` 查看当前选择的回退不同。


若要查询某个可执行命令实际由哪个工具、哪个运行时提供（尤其是动态包或全局 CLI），
用 `osdk-shim --resolve-json <命令>`，而不是从工具名猜 `osdk where` 的参数。
该接口不执行目标程序；详见 [shim 查询](../reshim/guide.md)。
