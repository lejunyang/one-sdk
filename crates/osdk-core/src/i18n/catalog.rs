//! The message catalog: key -> (english, chinese).
//!
//! Keys are grouped by prefix: `msg.*` runtime messages, `err.*` error text,
//! `help.*` CLI help (about/long/args), `ex.*` examples. Chinese may be empty
//! to fall back to English.

use std::collections::HashMap;

/// Build the catalog. Called once behind a `Lazy`.
pub fn build() -> HashMap<&'static str, (&'static str, &'static str)> {
    let mut m: HashMap<&'static str, (&'static str, &'static str)> = HashMap::new();

    // ---- runtime messages -------------------------------------------------
    m.insert(
        "err.reshim_conflicts",
        (
            "rebuilt non-conflicting shims; {count} command conflict(s) remain:\n{details}",
            "已重建无冲突的 shim；仍有 {count} 个命令冲突：\n{details}",
        ),
    );
    m.insert(
        "help.node.migrate.flag.to_global",
        ("Move into the shared npm prefix", "迁移到共享 npm prefix"),
    );
    m.insert(
        "help.node.migrate.arg.package",
        (
            "Select a source package. Replaces shared versions unless --keep-shared is set (repeatable)",
            "选择源包。默认替换共享版本，可用 --keep-shared 保留共享版本（可重复）",
        ),
    );
    m.insert(
        "help.node.migrate.flag.keep_shared",
        (
            "Keep selected shared packages and remove only their old Node-local copies",
            "保留选中的共享包，只清理它们在指定 Node 下的旧副本",
        ),
    );
    m.insert(
        "doctor.node_global",
        (
            "legacy Node-global {package} (Node {version}): {path}",
            "旧 Node 全局包 {package}（Node {version}）：{path}",
        ),
    );
    m.insert(
        "doctor.node_global_duplicate",
        (
            "shared duplicate {package}: {path}",
            "共享目录重复安装 {package}：{path}",
        ),
    );
    m.insert(
        "doctor.global_scripts_title",
        (
            "global {manager} packages at {path}:",
            "全局 {manager} 包（{path}）：",
        ),
    );
    m.insert(
        "doctor.global_scripts_candidate_title",
        (
            "global {manager} packages at {path} (installed but not selected, candidate policy only):",
            "全局 {manager} 包（{path}）：已安装但未选中，以下仅为候选版本的脚本策略：",
        ),
    );
    m.insert(
        "doctor.global_scripts_unknown",
        ("could not inspect {detail}", "无法检查 {detail}"),
    );
    m.insert(
        "doctor.global_scripts_missing_package",
        (
            "osdk install {tool}@{version} at {path} has an install receipt but no package files",
            "osdk 安装 {tool}@{version}（{path}）有安装记录，但包文件不存在",
        ),
    );
    m.insert(
        "doctor.global_scripts_no_metadata",
        (
            "osdk install {tool}@{version} at {path} has an install receipt, but no readable package metadata was found",
            "osdk 安装 {tool}@{version}（{path}）有安装记录，但未取得可诊断的包元数据",
        ),
    );
    m.insert(
        "doctor.global_scripts_failed",
        (
            "global install-script diagnosis failed: {error}",
            "全局包安装脚本诊断失败：{error}",
        ),
    );
    m.insert("global.scripts.source_cli", ("command line", "命令行"));
    m.insert("global.scripts.source_env", ("environment", "环境变量"));
    m.insert(
        "global.scripts.source_default",
        ("manager default", "包管理器默认策略"),
    );
    m.insert(
        "global.scripts.source_osdk",
        ("osdk install options", "osdk 安装选项"),
    );
    m.insert(
        "global.scripts.reason_ignore",
        ("ignore-scripts is enabled", "已启用 ignore-scripts"),
    );
    m.insert(
        "global.scripts.reason_not_listed",
        (
            "the allow-scripts list does not cover this package",
            "allow-scripts 列表未覆盖该包",
        ),
    );
    m.insert(
        "global.scripts.reason_not_approved",
        (
            "build scripts are not approved for this package",
            "该包的构建脚本未获批准",
        ),
    );
    m.insert(
        "global.scripts.reason_version",
        (
            "this manager version cannot be evaluated safely",
            "无法可靠判断该包管理器版本的策略",
        ),
    );
    m.insert("global.scripts.state_missing", ("missing", "不存在"));
    m.insert(
        "global.scripts.state_exe_shell",
        (
            "a shell script with an .exe name",
            "是以 .exe 命名的 shell 脚本",
        ),
    );
    m.insert(
        "global.scripts.state_unreadable",
        ("unreadable", "无法读取"),
    );
    m.insert(
        "global.scripts.inspect_ignore",
        (
            "ignore-scripts overrides every allow entry",
            "ignore-scripts 会覆盖所有放行规则",
        ),
    );
    m.insert(
        "global.scripts.inspect_unknown",
        (
            "the effective script policy could not be determined",
            "无法确定当前有效脚本策略",
        ),
    );
    m.insert(
        "global.scripts.inspect_unreadable",
        (
            "one or more package-manager config files could not be read",
            "有包管理器配置文件无法读取",
        ),
    );
    m.insert(
        "global.scripts.inspect_manager",
        (
            "the {manager} version of {path} could not be read",
            "无法读取 {path} 的 {manager} 版本",
        ),
    );
    m.insert(
        "global.scripts.inspect_pnpm_workspace",
        (
            "the pnpm global workspace build rules could not be fully resolved",
            "无法完整解析 pnpm 全局 workspace 的构建放行规则",
        ),
    );
    m.insert(
        "global.scripts.inspect_build_policy",
        (
            "unrecognized build policy `{raw}`",
            "无法识别构建策略 `{raw}`",
        ),
    );
    m.insert(
        "global.scripts.inspect_unverified_source",
        (
            "the resolved source could not be verified for an allow-scripts entry",
            "无法核实 allow-scripts 条目所需的实际安装来源",
        ),
    );
    m.insert(
        "global.scripts.inspect_source",
        (
            "the resolved source of {package} could not be verified against allow-scripts",
            "无法用 allow-scripts 核实 {package} 的实际安装来源",
        ),
    );
    m.insert(
        "global.scripts.inspect_original",
        ("reinstall {package} through osdk with the same original source; osdk cannot reconstruct it from the install receipt", "请通过 osdk 按原来源重装 {package}；安装记录不足以还原该来源"),
    );
    m.insert(
        "global.scripts.blocked",
        (
            "global package {package} declares install scripts ({scripts}), but the effective policy did not allow them: {reason} (source: {source}). The package was installed; files those scripts create may be missing.",
            "全局包 {package} 声明了安装脚本（{scripts}），但当前有效策略未放行：{reason}（来源：{source}）。包本身已安装，脚本生成的文件可能缺失。",
        ),
    );
    m.insert(
        "global.scripts.unknown",
        (
            "global package {package} declares install scripts ({scripts}); the effective policy could not be determined: {reason}{locations}.",
            "全局包 {package} 声明了安装脚本（{scripts}），但无法确定当前有效策略：{reason}{locations}。",
        ),
    );
    m.insert(
        "global.scripts.artifact",
        (
            "global package {package}: command `{command}` points at {path}, which is {state}.",
            "全局包 {package}：命令 `{command}` 指向 {path}，该文件{state}。",
        ),
    );
    m.insert(
        "global.scripts.npm_allow",
        (
            "To allow these scripts and reinstall this package in one global install: npm install -g --allow-scripts={entry} {spec}. To persist it for your user: npm config set allow-scripts={entry} --location=user. Effective config: {source}.",
            "允许这些脚本并重装该包：npm install -g --allow-scripts={entry} {spec}；为当前用户持久化：npm config set allow-scripts={entry} --location=user。当前有效配置：{source}。",
        ),
    );
    m.insert(
        "global.scripts.npm_allow_unverified",
        (
            "Verify the package's resolved source in the global .package-lock.json or the original install command, then add --allow-scripts=<SOURCE> to that original global install command and reinstall. Replace <SOURCE> with the verified permission identity; do not infer a registry package from its name.",
            "请从全局 .package-lock.json 或原安装命令核实包的实际来源，再在原全局安装命令中加上 --allow-scripts=<SOURCE> 后重装。将 <SOURCE> 替换为核实后的许可身份，不要按包名猜测 registry 安装目标。",
        ),
    );
    m.insert(
        "global.scripts.npm_allow_original",
        (
            "To allow these scripts, add --allow-scripts={entry} to the original global install command and reinstall. To persist it for your user: npm config set allow-scripts={entry} --location=user. Effective config: {source}.",
            "如需放行这些脚本，请在原全局安装命令中加上 --allow-scripts={entry} 后重装；为当前用户持久化：npm config set allow-scripts={entry} --location=user。当前有效配置：{source}。",
        ),
    );
    m.insert(
        "global.scripts.pnpm_allow",
        (
            "To allow this package's build scripts and reinstall it: pnpm add -g --allow-build={entry} {spec} (or approve builds in the global config). Effective config: {source}.",
            "放行该包的构建脚本并重装：pnpm add -g --allow-build={entry} {spec}（或在全局配置中批准构建）。当前有效配置：{source}。",
        ),
    );
    m.insert(
        "global.scripts.pnpm_allow_original",
        (
            "To allow this package's build scripts, add --allow-build={entry} to the original global install command and reinstall (or approve builds in the global config). Effective config: {source}.",
            "如需放行该包的构建脚本，请在原全局安装命令中加上 --allow-build={entry} 后重装（或在全局配置中批准构建）。当前有效配置：{source}。",
        ),
    );
    m.insert(
        "global.scripts.reinstall_npm",
        (
            "If the files are still missing after allowing scripts, reinstall the same registry package: npm install -g {spec}.",
            "放行脚本后文件仍缺失时，按同一来源重装：npm install -g {spec}。",
        ),
    );
    m.insert(
        "global.scripts.reinstall_pnpm",
        (
            "If the files are still missing after allowing scripts, reinstall the same registry package: pnpm add -g {spec}.",
            "放行脚本后文件仍缺失时，按同一来源重装：pnpm add -g {spec}。",
        ),
    );
    m.insert(
        "global.scripts.reinstall_original",
        (
            "Reinstall {package} from the original source (local path, link, or alias); do not substitute a registry package.",
            "请按原来源（本地路径、链接或别名）重装 {package}，不要换成 registry 包。",
        ),
    );
    m.insert(
        "global.scripts.osdk_reinstall",
        (
            "This package was installed by osdk with its own isolated configuration, which never reads your npmrc. To reinstall it through osdk with build scripts allowed: osdk use -g {tool} {options}. osdk does not edit npmrc or run package scripts.",
            "该包由 osdk 以自有隔离配置安装，不会读取你的 npmrc。如需在允许构建脚本后通过 osdk 重装：osdk use -g {tool} {options}。osdk 不会修改 npmrc，也不会运行包脚本。",
        ),
    );
    m.insert(
        "global.scripts.inspect",
        (
            "Inspect the effective configuration ({reason}) at: {locations}. osdk does not modify these files or run package scripts.",
            "请检查当前有效配置（{reason}）：{locations}。osdk 不会修改这些文件，也不会运行包脚本。",
        ),
    );
    m.insert(
        "msg.node_migrate_duplicate",
        (
            "{name}: Node {source} / npm {target}\n    keep shared: --keep-shared --package {name}\n    select Node: --package {name}",
            "{name}：Node {source} / npm {target}\n    保留共享版本：--keep-shared --package {name}\n    选择 Node 版本：--package {name}",
        ),
    );
    m.insert(
        "msg.node_migrate_keep",
        (
            "keep {shared}; remove legacy {legacy}",
            "保留共享版 {shared}，清理旧副本 {legacy}",
        ),
    );
    m.insert(
        "msg.node_migrate_kept",
        (
            "kept {count} shared package(s); legacy copies removed",
            "已保留 {count} 个共享包，旧副本已清理",
        ),
    );
    m.insert(
        "msg.node_migrate_replace",
        (
            "{package} (replaces shared {version})",
            "{package}（替换共享版本 {version}）",
        ),
    );
    m.insert(
        "msg.node_migrate_previewing",
        (
            "Preview: Node {version} -> shared npm",
            "预览：Node {version} → 共享 npm",
        ),
    );
    m.insert(
        "msg.node_migrate_applying",
        (
            "Migrating: Node {version} -> shared npm",
            "迁移：Node {version} → 共享 npm",
        ),
    );
    m.insert(
        "msg.node_migrate_target",
        ("Target:\n  {path}", "目标目录：\n  {path}"),
    );
    m.insert(
        "msg.node_migrate_preview_only",
        (
            "Preview only; add --apply to run.",
            "仅预览；加 --apply 执行。",
        ),
    );
    m.insert(
        "msg.node_migrate_preview_conflicts",
        (
            "Preview only; resolve version conflicts first.",
            "仅预览；请先选择冲突版本。",
        ),
    );
    m.insert(
        "err.node_migrate_select_duplicate",
        (
            "version conflicts; no packages changed",
            "版本冲突，未修改任何包",
        ),
    );
    m.insert(
        "msg.node_migrate_shared",
        (
            "migrated {count} package(s); legacy copies removed",
            "已迁移 {count} 个包，旧副本已清理",
        ),
    );
    m.insert(
        "msg.installing",
        ("installing {tool} ...", "正在安装 {tool} ..."),
    );
    m.insert("msg.installed", ("installed {tool}", "已安装 {tool}"));
    m.insert(
        "msg.already_installed",
        ("{tool} already installed", "{tool} 已安装"),
    );
    m.insert(
        "msg.up_to_date",
        ("{tool} is up to date", "{tool} 已是最新"),
    );
    m.insert("msg.uninstalled", ("uninstalled {tool}", "已卸载 {tool}"));
    m.insert(
        "err.view_members_missing",
        (
            "{count} model(s) could not be restored to their view; pull or import them again, then rebuild",
            "有 {count} 个模型没能恢复到视图里；重新拉取或导入后再重建",
        ),
    );
    m.insert(
        "msg.model_env_enabled",
        (
            "enabled global {provider} model environment{mode}",
            "已启用全局 {provider} 模型环境{mode}",
        ),
    );
    m.insert(
        "msg.model_env_disabled",
        (
            "disabled global {provider} model environment",
            "已停用全局 {provider} 模型环境",
        ),
    );
    m.insert(
        "msg.model_env_refresh",
        (
            "active osdk shells refresh on the next prompt",
            "已激活 osdk 的 shell 会在下一个提示符自动刷新",
        ),
    );
    m.insert("label.enabled", ("enabled", "已启用"));
    m.insert("label.disabled", ("disabled", "已停用"));
    m.insert("label.force", (" (force)", "（强制覆盖）"));
    m.insert("msg.registry_manager_header", ("{manager}:", "{manager}："));
    m.insert("label.registry_pass_through", ("pass-through", "透传"));
    m.insert("label.registry_healthy", ("healthy", "健康"));
    m.insert("label.registry_unavailable", ("unavailable", "不可用"));
    m.insert("label.registry_selected", ("selected", "已选择"));
    m.insert("label.registry_ok", ("ok", "正常"));
    m.insert(
        "msg.registry_no_healthy_candidate",
        ("no healthy candidate", "没有健康候选"),
    );
    m.insert("msg.cancelled", ("cancelled", "已取消"));
    m.insert(
        "msg.self_versions",
        (
            "osdk {current} installed; {available} available",
            "已安装 osdk {current}；可用版本 {available}",
        ),
    );
    m.insert(
        "msg.self_source",
        ("source: {id} ({url})", "下载源：{id}（{url}）"),
    );
    m.insert(
        "msg.self_up_to_date",
        (
            "osdk {version} is already the newest version",
            "osdk {version} 已是最新版本",
        ),
    );
    m.insert(
        "msg.self_dry_run",
        (
            "would upgrade to osdk {version}; rerun without --dry-run to apply",
            "将升级到 osdk {version}；去掉 --dry-run 后重新运行即可执行",
        ),
    );
    m.insert(
        "msg.self_upgrading",
        (
            "upgrading osdk to {version} ...",
            "正在升级 osdk 到 {version} ...",
        ),
    );
    m.insert(
        "msg.self_checksum_missing",
        (
            "warning: no published checksum for {file}; installed without verification",
            "警告：{file} 没有发布校验和；已在未校验的情况下安装",
        ),
    );
    m.insert(
        "msg.self_upgraded",
        (
            "upgraded osdk to {version} in {dir}",
            "已在 {dir} 将 osdk 升级到 {version}",
        ),
    );
    m.insert(
        "msg.self_programs",
        ("replaced programs: {programs}", "已替换的程序：{programs}"),
    );
    m.insert(
        "msg.config_trusted",
        (
            "trusted project config {path} ({hash})",
            "已信任项目配置 {path}（{hash}）",
        ),
    );
    m.insert(
        "msg.config_untrusted",
        (
            "removed trust for project config {path}",
            "已取消信任项目配置 {path}",
        ),
    );
    m.insert(
        "msg.config_was_not_trusted",
        (
            "project config was not trusted: {path}",
            "项目配置原本未受信任：{path}",
        ),
    );
    m.insert(
        "msg.node_migrate_skip_npm",
        (
            "skip npm itself (managed by the target Node installation)",
            "跳过 npm 自身（由目标 Node 安装管理）",
        ),
    );
    m.insert(
        "msg.node_migrate_skip_native",
        (
            "skip native or install-script package {package}",
            "跳过原生或含安装脚本的包 {package}",
        ),
    );
    m.insert(
        "msg.node_migrate_skip_scripts_shared",
        (
            "skip {package} (scripts disabled; source kept)\n    include: --package {name} --allow-scripts",
            "跳过 {package}（未允许安装脚本，保留源副本）\n    允许迁移：--package {name} --allow-scripts",
        ),
    );
    m.insert(
        "msg.node_migrate_scripts_enabled",
        (
            "Scripts: enabled (including dependencies)",
            "安装脚本：启用（含依赖）",
        ),
    );
    m.insert(
        "msg.node_migrate_skip_local",
        (
            "skip linked or aliased package {package}; reinstall it separately from its original source",
            "跳过本地链接或别名包 {package}；请从其原始来源单独重新安装",
        ),
    );
    m.insert(
        "msg.node_migrate_nothing",
        (
            "no global npm packages need migration",
            "没有需要迁移的全局 npm 包",
        ),
    );
    m.insert(
        "msg.node_migrate_plan",
        ("would install {package}", "将安装 {package}"),
    );
    m.insert(
        "msg.node_migrate_dry_run",
        (
            "dry-run only; rerun with --apply to migrate",
            "当前仅演练；使用 --apply 重新运行以执行迁移",
        ),
    );
    m.insert(
        "msg.node_migrate_applied",
        (
            "migrated {count} global package(s) to Node {version}",
            "已将 {count} 个全局包迁移到 Node {version}",
        ),
    );
    m.insert(
        "msg.rust_markers_repaired",
        (
            "Rust markers repaired: {created} created, {removed} removed",
            "Rust 标记已修复：创建 {created} 个，移除 {removed} 个",
        ),
    );
    m.insert(
        "msg.rust_override_imported",
        (
            "imported rustup override {toolchain} into {path}",
            "已将 rustup override {toolchain} 导入 {path}",
        ),
    );
    m.insert(
        "msg.rust_override_exported",
        (
            "exported Rust {toolchain} override for {path}",
            "已为 {path} 导出 Rust {toolchain} override",
        ),
    );
    m.insert(
        "msg.rust_toolchain_linked",
        (
            "linked Rust toolchain {name} -> {path}",
            "已链接 Rust 工具链 {name} -> {path}",
        ),
    );
    m.insert(
        "msg.nothing_to_install",
        (
            "nothing to install (no tools given and no config pins found)",
            "没有可安装项（未提供工具，且配置中无固定版本）",
        ),
    );
    m.insert(
        "msg.pinned_global",
        (
            "pinned {tool}@{ver} in user config",
            "已在用户配置中固定 {tool}@{ver}",
        ),
    );
    m.insert(
        "msg.pinned_project",
        (
            "pinned {tool}@{ver} in {path}",
            "已在 {path} 中固定 {tool}@{ver}",
        ),
    );
    m.insert(
        "msg.no_tools_installed",
        ("no tools installed yet", "尚未安装任何工具"),
    );
    m.insert(
        "msg.no_matching_versions",
        ("(no matching versions)", "（没有匹配的版本）"),
    );
    m.insert("label.not_installed", ("not installed", "未安装"));
    m.insert(
        "msg.no_active",
        (
            "no active versions for this directory",
            "当前目录没有生效的版本",
        ),
    );
    m.insert(
        "msg.pruned",
        (
            "pruned {count} object(s), {size} freed",
            "已清理 {count} 个对象，释放 {size}",
        ),
    );
    m.insert(
        "msg.pruned_store",
        (
            "pruned {count} store object(s), {size} freed",
            "已清理存储区 {count} 个对象，释放 {size}",
        ),
    );
    m.insert(
        "msg.prune_dry_run",
        (
            "(dry-run) would prune {count} object(s), {bytes} logical bytes",
            "（预览）可清理 {count} 个对象，逻辑大小共 {bytes} 字节",
        ),
    );
    m.insert(
        "msg.prune_more",
        ("... {count} more object(s)", "另有 {count} 个对象未列出"),
    );
    m.insert(
        "msg.reshimmed",
        ("regenerated {count} shim(s)", "已重新生成 {count} 个 shim"),
    );
    m.insert(
        "msg.global_command_shim_generated",
        (
            "generated global command shim `{name}`",
            "已生成全局命令垫片 `{name}`",
        ),
    );
    m.insert(
        "msg.shim_bin_missing",
        (
            "warning: osdk-shim binary not found; skipping shim generation",
            "警告：未找到 osdk-shim 可执行文件；跳过 shim 生成",
        ),
    );
    m.insert(
        "msg.probing",
        ("probing sources for {tool} ...", "正在探测 {tool} 的源 ..."),
    );
    m.insert("msg.unreachable", ("unreachable", "不可达"));
    m.insert(
        "msg.source_added",
        (
            "added custom source {id} for {tool}",
            "已为 {tool} 添加自定义源 {id}",
        ),
    );
    m.insert(
        "msg.source_removed",
        (
            "removed custom source {id} from {tool}",
            "已从 {tool} 移除自定义源 {id}",
        ),
    );
    m.insert(
        "msg.source_not_found",
        (
            "no custom source {id} found for {tool}",
            "{tool} 未找到自定义源 {id}",
        ),
    );
    m.insert(
        "log.source_override_unmatched",
        (
            "--source did not match any candidate for {tool}, so osdk will rank the available sources as usual.",
            "--source 未匹配到 {tool} 的候选源，继续按原有策略排序。",
        ),
    );
    m.insert(
        "msg.source_pinned",
        ("pinned {tool} to source {id}", "已将 {tool} 固定到源 {id}"),
    );
    m.insert(
        "msg.rust_pin_needs_managed_toolchain",
        (
            "note: this pin applies only to Rust installed by osdk (`osdk install rust`); it does not change a rustup already on your PATH",
            "提示：该固定只对 osdk 安装的 Rust 生效（`osdk install rust`），不会修改 PATH 中已有的 rustup",
        ),
    );
    m.insert(
        "warn.avd_home_mismatch",
        (
            "warning: {variable} points at {external}, but osdk keeps its AVDs in {managed}; devices created by `osdk android avd create` will not be found there. Unset {variable} to use the managed location.",
            "警告：{variable} 指向 {external}，而 osdk 的 AVD 存放在 {managed}；`osdk android avd create` 创建的设备在那里找不到。取消设置 {variable} 即可使用受管目录。",
        ),
    );
    m.insert(
        "warn.lock_tools_not_declared",
        (
            "warning: osdk.lock still pins {tools}, which the project no longer declares; they are installed from the lock as-is. Run `osdk lock` to rebuild it from osdk.toml",
            "警告：osdk.lock 仍固定了 {tools}，但项目已不再声明；本次仍按 lock 原样安装。运行 `osdk lock` 按 osdk.toml 重建 lock",
        ),
    );
    m.insert(
        "err.hook_env_failed",
        (
            "osdk cannot activate {dir}: {error}. Run `osdk install` there to install its pinned tools",
            "osdk 无法激活 {dir}：{error}。在该目录运行 `osdk install` 安装其固定的工具",
        ),
    );
    m.insert(
        "msg.registry_selected_unverified",
        (
            "no registry answered within the probe budget; using the first that timed out, with the package manager's own timeouts",
            "没有 registry 在探测预算内响应；改用第一个超时的候选，由包管理器按自己的超时访问",
        ),
    );
    m.insert(
        "msg.repairing_zip_links",
        (
            "{tool}: {count} symlinks were extracted as plain files by an older osdk; reinstalling to restore them",
            "{tool}：旧版 osdk 把 {count} 个符号链接解压成了普通文件；正在重新安装以还原",
        ),
    );
    m.insert(
        "warn.activation_missing_tools",
        (
            "osdk: {dir}: not installed: {tools}; the other tools are active. Run `osdk install` to install them",
            "osdk：{dir}：未安装 {tools}；其余工具已激活。运行 `osdk install` 安装",
        ),
    );
    m.insert(
        "warn.lock_archive_other_arch",
        (
            "{tool}: only its {host} archive is known here, so {platform} is locked to the version without an archive",
            "{tool}：这里只有它的 {host} 归档，{platform} 只锁定版本，不记录归档",
        ),
    );
    m.insert(
        "warn.lock_requests_changed",
        (
            "warning: osdk.toml changed {changes} since osdk.lock was written; this install still uses the locked versions. Run `osdk lock` (or `osdk upgrade`) to re-resolve",
            "警告：osdk.lock 写入后 osdk.toml 改动了 {changes}；本次安装仍使用 lock 中的版本。运行 `osdk lock`（或 `osdk upgrade`）重新解析",
        ),
    );
    m.insert(
        "warn.lock_tools_missing",
        (
            "warning: the project declares {tools}, which osdk.lock does not pin, so this install skips them. Run `osdk lock` to add them",
            "警告：项目声明了 {tools}，但 osdk.lock 中没有，本次安装不会安装它们。运行 `osdk lock` 补上",
        ),
    );
    m.insert(
        "warn.unresolved_tool_entry",
        (
            "warning: ignoring [tools] entry `{tool} = \"{spec}\"`: `{tool}` is not a known backend and `{spec}` does not name one (e.g. `npm:pkg@1`); check the spelling",
            "警告：已忽略 [tools] 条目 `{tool} = \"{spec}\"`：`{tool}` 不是已知 backend，`{spec}` 也没有指向任何 backend（例如 `npm:pkg@1`）；请检查拼写",
        ),
    );
    m.insert(
        "warn.env_source_invalid",
        (
            "warning: ignoring {variable} for {tool}: {reason}. osdk will select among its built-in sources instead; pass --source-mode env to require this value.",
            "警告：已忽略 {tool} 的 {variable}：{reason}。osdk 将改用内置源进行选择；如需强制使用该值，请传入 --source-mode env。",
        ),
    );
    m.insert(
        "err.env_source_missing",
        (
            "--source-mode env requires a mirror environment variable for {tool}, but none is set",
            "--source-mode env 需要为 {tool} 设置镜像环境变量，但当前未设置",
        ),
    );
    m.insert(
        "err.env_source_invalid",
        (
            "--source-mode env was requested but {variable} is unusable: {reason}",
            "已指定 --source-mode env，但 {variable} 不可用：{reason}",
        ),
    );
    m.insert(
        "msg.source_unpinned",
        ("unpinned {tool}", "已取消 {tool} 的源固定"),
    );
    m.insert(
        "msg.sources_header",
        (
            "sources for {tool} (selection: {mode}):",
            "{tool} 的源（选择策略：{mode}）：",
        ),
    );
    m.insert(
        "msg.cache_cleared",
        (
            "cleared the download, uv and pip caches (CAS and installs kept)",
            "已清理下载缓存、uv 缓存和 pip 缓存（保留 CAS 和已安装内容）",
        ),
    );
    m.insert(
        "err.cache_clean_downloads",
        (
            "download cache cleanup failed before uv and pip cleanup",
            "下载缓存清理失败，尚未清理 uv 和 pip 缓存",
        ),
    );
    m.insert(
        "err.cache_clean_uv",
        (
            "download cache cleanup completed. uv cache cleanup failed before pip cleanup",
            "下载缓存已清理。uv 缓存清理失败，尚未清理 pip 缓存",
        ),
    );
    m.insert(
        "err.cache_clean_pip",
        (
            "download and uv cache cleanup completed. pip cache cleanup failed and may be partial",
            "下载缓存和 uv 缓存已清理。pip 缓存清理失败，可能已删除部分内容",
        ),
    );
    m.insert(
        "warn.pip_cache_in_use",
        (
            "warning: pip cache {path} has no shared cleanup lock. Run cache clean after pip installs finish.",
            "警告：pip 缓存 {path} 没有共享清理锁，请在 pip 安装结束后再执行 cache clean。",
        ),
    );
    m.insert(
        "err.uv_cache_busy",
        (
            "uv cache {path} is in use. Retry after uv exits.",
            "uv 缓存 {path} 正在使用，请在 uv 退出后重试。",
        ),
    );
    m.insert(
        "msg.uv_cache_native",
        (
            "running managed uv cache {operation} for {path}. uv may wait for active installs.",
            "正在用受管 uv 对 {path} 执行 cache {operation}，uv 可能等待正在进行的安装。",
        ),
    );
    m.insert(
        "msg.uv_cache_empty",
        ("no managed uv cache to prune", "没有可回收的受管 uv 缓存"),
    );
    m.insert(
        "msg.uv_cache_prune_unavailable",
        (
            "managed uv is unavailable. To prune the cache, run `osdk install pypi:uv`.",
            "受管 uv 不可用。要回收缓存，请先运行 `osdk install pypi:uv`。",
        ),
    );
    m.insert(
        "err.uv_cache_version",
        (
            "uv {version} installs without the shared cache lock. Upgrade to uv {minimum} or later to maintain this cache.",
            "uv {version} 安装时不持有共享缓存锁。请升级到 uv {minimum} 或更高版本后再维护缓存。",
        ),
    );
    m.insert(
        "err.uv_cache_unknown_version",
        (
            "could not determine the managed uv version from `{path} --version`",
            "无法通过 `{path} --version` 识别受管 uv 的版本",
        ),
    );
    m.insert(
        "err.uv_cache_probe",
        (
            "could not check the managed uv version at {path} ({cause})",
            "无法检查 {path} 中受管 uv 的版本（{cause}）",
        ),
    );
    m.insert(
        "err.uv_cache_command",
        (
            "`uv cache {operation}` failed for {path} ({cause})",
            "`uv cache {operation}` 对 {path} 执行失败（{cause}）",
        ),
    );
    m.insert(
        "prompt.uninstall",
        (
            "Uninstall {tool} and reclaim its unreferenced store objects?",
            "要卸载 {tool} 并回收其未引用的存储对象吗？",
        ),
    );
    m.insert(
        "prompt.cache_clean",
        (
            "Remove downloaded archives and the Python installer caches from the shared cache?",
            "要从共享缓存中删除下载归档与 Python 安装器缓存吗？",
        ),
    );
    m.insert(
        "prompt.prune",
        (
            "Delete all unreferenced objects from the content store?",
            "要删除内容存储中所有未引用的对象吗？",
        ),
    );
    m.insert(
        "prompt.trust_config",
        (
            "Trust project config {path} until its normalized content or path changes?",
            "要信任项目配置 {path}，直到其规范化内容或路径发生变化吗？",
        ),
    );
    m.insert(
        "prompt.trust_after_set",
        (
            "This setting makes {path} trust-required. Trust it now?",
            "该设置会使 {path} 需要信任。现在信任它吗？",
        ),
    );
    m.insert(
        "msg.trust_declined_after_set",
        (
            "left untrusted; osdk will refuse to run here until you run `osdk trust {path}`",
            "保持未信任；在你运行 `osdk trust {path}` 之前，osdk 将拒绝在该目录下运行",
        ),
    );
    m.insert("prompt.yes_no", ("[y/N]:", "[是/否]："));
    m.insert("label.pinned", ("[pinned]", "[已固定]"));
    m.insert("label.error", ("error", "错误"));
    m.insert("label.warning", ("warning", "警告"));
    m.insert("task.no_tasks", ("no tasks defined", "未定义任何任务"));
    m.insert("task.up_to_date", ("up to date, skipped", "已是最新，跳过"));
    m.insert("task.alias_prefix", ("alias: ", "别名："));
    m.insert(
        "task.unavailable_here",
        ("unavailable here: ", "在此平台不可用："),
    );
    m.insert(
        "task.failure_ignored",
        ("   (failure ignored)", "   （忽略失败）"),
    );
    m.insert(
        "task.windows_invisible",
        (
            "   (not runnable on Windows: needs a known extension or a shebang)",
            "   （Windows 无法执行：需要可识别的扩展名或 shebang）",
        ),
    );
    m.insert("label.trust.active", ("active", "生效中"));
    m.insert("label.trust.changed", ("changed", "内容已变"));
    m.insert("label.trust.missing", ("missing", "文件已不存在"));
    m.insert("label.trust.unreachable", ("unreachable", "路径不可达"));
    m.insert(
        "msg.trust_prune_nothing",
        (
            "nothing to prune: every record's config file is still in place",
            "没有可清理的记录：每条记录的配置文件都还在",
        ),
    );
    m.insert(
        "msg.trust_prune_dry_run",
        (
            "would remove {count} record(s) whose config file no longer exists; rerun without --dry-run to apply",
            "将移除 {count} 条配置文件已不存在的记录；去掉 --dry-run 重新运行即可执行",
        ),
    );
    m.insert(
        "msg.trust_pruned",
        (
            "removed {count} record(s) whose config file no longer exists",
            "已移除 {count} 条配置文件已不存在的记录",
        ),
    );
    m.insert("label.container.healthy", ("healthy", "健康"));
    m.insert("label.container.degraded", ("degraded", "降级"));
    m.insert("label.container.not_installed", ("not installed", "未安装"));
    m.insert("label.container.client_only", ("client only", "仅客户端"));
    m.insert("label.container.unreachable", ("unreachable", "不可达"));
    m.insert(
        "label.container.permission_denied",
        ("permission denied", "权限不足"),
    );
    m.insert(
        "msg.container.docker_permission_heading",
        (
            "Docker denied access to the current user. To keep osdk unprivileged:",
            "Docker 拒绝了当前用户访问。要让 osdk 保持普通用户运行：",
        ),
    );
    m.insert(
        "msg.container.docker_permission_rootless",
        (
            "preferred: install/start rootless Docker, then run `docker context use rootless`",
            "推荐：安装并启动 rootless Docker，再运行 `docker context use rootless`",
        ),
    );
    m.insert(
        "msg.container.docker_permission_group",
        (
            "trusted rootful host only: run `sudo usermod -aG docker \"$USER\"`, then sign out and back in",
            "仅限可信的 rootful 主机：运行 `sudo usermod -aG docker \"$USER\"`，然后退出并重新登录",
        ),
    );
    m.insert(
        "msg.container.docker_permission_warning",
        (
            "warning: the docker group grants root-equivalent host access; never chmod the socket or routinely run osdk with sudo",
            "警告：docker 组授予近似 root 的主机权限；不要 chmod socket，也不要日常使用 sudo 运行 osdk",
        ),
    );
    m.insert(
        "msg.container.docker_permission_other_platform",
        (
            "check the selected Docker context and endpoint permissions; do not routinely run osdk as root or Administrator",
            "检查选中的 Docker context 与 endpoint 权限；不要日常以 root 或管理员身份运行 osdk",
        ),
    );
    m.insert(
        "label.container.unsupported_version",
        ("unsupported version", "版本不受支持"),
    );
    m.insert("label.container.cache.available", ("available", "可用"));
    m.insert("label.container.cache.timed_out", ("timed out", "超时"));
    m.insert(
        "label.container.cache.unsupported",
        ("unsupported", "不支持"),
    );
    m.insert(
        "label.container.cache.output_truncated",
        ("output truncated", "输出已截断"),
    );
    m.insert(
        "label.container.cache.invalid_output",
        ("invalid output", "输出无效"),
    );
    m.insert(
        "label.container.cache.command_failed",
        ("command failed", "命令失败"),
    );
    m.insert("label.container.cache.images", ("images", "镜像"));
    m.insert("label.container.cache.containers", ("containers", "容器"));
    m.insert("label.container.warning", ("warning", "警告"));
    m.insert("label.container.plan.ready", ("ready", "可执行"));
    m.insert(
        "label.container.plan.manual_only",
        ("manual only", "仅可手动执行"),
    );
    m.insert(
        "label.container.registry.authentication_required",
        ("authentication required", "需要认证"),
    );
    m.insert(
        "label.container.registry.access_denied",
        ("access denied", "访问被拒绝"),
    );
    m.insert(
        "label.container.registry.rate_limited",
        ("rate limited", "请求受限"),
    );
    m.insert(
        "label.container.registry.not_found",
        ("not found", "未找到"),
    );
    m.insert("label.container.registry.timed_out", ("timed out", "超时"));
    m.insert(
        "label.container.registry.protocol_error",
        ("protocol error", "协议错误"),
    );
    m.insert("label.container.registry.corrupt", ("corrupt", "内容损坏"));
    m.insert(
        "label.container.registry.limit_exceeded",
        ("limit exceeded", "超过限制"),
    );
    for (key, english, chinese) in [
        ("available", "available", "可用"),
        ("bearer_challenge", "bearer-challenge", "Bearer 质询"),
        (
            "authentication_required",
            "authentication-required",
            "需要认证",
        ),
        ("access_denied", "access-denied", "访问被拒绝"),
        ("rate_limited", "rate-limited", "请求受限"),
        ("not_found", "not-found", "未找到"),
        ("server_error", "server-error", "服务端错误"),
        ("redirect_rejected", "redirect-rejected", "重定向被拒绝"),
        ("invalid_challenge", "invalid-challenge", "认证质询无效"),
        (
            "unexpected_response",
            "unexpected-response",
            "响应不符合预期",
        ),
        ("unreachable", "unreachable", "不可达"),
        ("timed_out", "timed-out", "超时"),
        ("body_too_large", "body-too-large", "响应体过大"),
        ("request_limit", "request-limit", "超过请求上限"),
        ("not_tested", "not-tested", "未测试"),
        ("verified", "verified", "已验证"),
        ("invalid_media_type", "invalid-media-type", "媒体类型无效"),
        ("invalid_manifest", "invalid-manifest", "Manifest 无效"),
        ("digest_mismatch", "digest-mismatch", "摘要不匹配"),
        ("size_mismatch", "size-mismatch", "大小不匹配"),
        ("platform_not_found", "platform-not-found", "未找到平台"),
        ("not_requested", "not-requested", "未请求"),
        ("equivalent", "equivalent", "内容一致"),
        ("diverged", "diverged", "内容不一致"),
        ("invalid_response", "invalid-response", "响应无效"),
        ("supported", "supported", "支持"),
        ("ignored", "range-ignored", "忽略 Range"),
        ("unsatisfiable", "unsatisfiable", "范围不可满足"),
        ("malformed", "malformed", "响应格式错误"),
        ("not_available", "not-available", "不可用"),
    ] {
        m.insert(
            match key {
                "available" => "label.container.registry_check.available",
                "bearer_challenge" => "label.container.registry_check.bearer_challenge",
                "authentication_required" => {
                    "label.container.registry_check.authentication_required"
                }
                "access_denied" => "label.container.registry_check.access_denied",
                "rate_limited" => "label.container.registry_check.rate_limited",
                "not_found" => "label.container.registry_check.not_found",
                "server_error" => "label.container.registry_check.server_error",
                "redirect_rejected" => "label.container.registry_check.redirect_rejected",
                "invalid_challenge" => "label.container.registry_check.invalid_challenge",
                "unexpected_response" => "label.container.registry_check.unexpected_response",
                "unreachable" => "label.container.registry_check.unreachable",
                "timed_out" => "label.container.registry_check.timed_out",
                "body_too_large" => "label.container.registry_check.body_too_large",
                "request_limit" => "label.container.registry_check.request_limit",
                "not_tested" => "label.container.registry_check.not_tested",
                "verified" => "label.container.registry_check.verified",
                "invalid_media_type" => "label.container.registry_check.invalid_media_type",
                "invalid_manifest" => "label.container.registry_check.invalid_manifest",
                "digest_mismatch" => "label.container.registry_check.digest_mismatch",
                "size_mismatch" => "label.container.registry_check.size_mismatch",
                "platform_not_found" => "label.container.registry_check.platform_not_found",
                "not_requested" => "label.container.registry_check.not_requested",
                "equivalent" => "label.container.registry_check.equivalent",
                "diverged" => "label.container.registry_check.diverged",
                "invalid_response" => "label.container.registry_check.invalid_response",
                "supported" => "label.container.registry_check.supported",
                "ignored" => "label.container.registry_check.ignored",
                "unsatisfiable" => "label.container.registry_check.unsatisfiable",
                "malformed" => "label.container.registry_check.malformed",
                "not_available" => "label.container.registry_check.not_available",
                _ => unreachable!(),
            },
            (english, chinese),
        );
    }
    m.insert("label.container.activation.none", ("none", "无需激活"));
    m.insert(
        "label.container.activation.restart_daemon",
        ("restart-daemon", "重启守护进程"),
    );
    m.insert(
        "label.container.activation.recreate_builder",
        ("recreate-builder", "重建构建器"),
    );
    for (key, english, chinese) in [
        (
            "anonymous_only_not_enforced",
            "anonymous-only-not-enforced",
            "原生配置无法强制仅匿名访问",
        ),
        (
            "docker_hub_only",
            "docker-hub-only",
            "Docker Engine 镜像仅支持 Docker Hub",
        ),
        (
            "resolution_separation_unavailable",
            "resolution-separation-unavailable",
            "无法分离标签解析与内容下载",
        ),
        ("remote_target", "remote-target", "目标为远程运行时"),
        (
            "managed_desktop",
            "managed-desktop",
            "目标由 Docker Desktop 管理",
        ),
        (
            "native_config_path_required",
            "native-config-path-required",
            "需要显式原生配置路径",
        ),
        (
            "containerd_config_path_missing",
            "containerd-config-path-missing",
            "containerd 缺少 registry config_path",
        ),
        (
            "existing_native_entries_preserved",
            "existing-native-entries-preserved",
            "保留现有原生配置项",
        ),
        (
            "daemon_restart_required",
            "daemon-restart-required",
            "需要重启守护进程",
        ),
        (
            "builder_recreate_required",
            "builder-recreate-required",
            "需要重建构建器",
        ),
        (
            "docker_driver_uses_engine_configuration",
            "docker-driver-uses-engine-configuration",
            "docker 驱动使用 Docker Engine 配置",
        ),
        (
            "external_builder_configuration",
            "external-builder-configuration",
            "构建器配置由外部管理",
        ),
    ] {
        m.insert(
            match key {
                "anonymous_only_not_enforced" => {
                    "label.container.plan_warning.anonymous_only_not_enforced"
                }
                "docker_hub_only" => "label.container.plan_warning.docker_hub_only",
                "resolution_separation_unavailable" => {
                    "label.container.plan_warning.resolution_separation_unavailable"
                }
                "remote_target" => "label.container.plan_warning.remote_target",
                "managed_desktop" => "label.container.plan_warning.managed_desktop",
                "native_config_path_required" => {
                    "label.container.plan_warning.native_config_path_required"
                }
                "containerd_config_path_missing" => {
                    "label.container.plan_warning.containerd_config_path_missing"
                }
                "existing_native_entries_preserved" => {
                    "label.container.plan_warning.existing_native_entries_preserved"
                }
                "daemon_restart_required" => "label.container.plan_warning.daemon_restart_required",
                "builder_recreate_required" => {
                    "label.container.plan_warning.builder_recreate_required"
                }
                "docker_driver_uses_engine_configuration" => {
                    "label.container.plan_warning.docker_driver_uses_engine_configuration"
                }
                "external_builder_configuration" => {
                    "label.container.plan_warning.external_builder_configuration"
                }
                _ => unreachable!(),
            },
            (english, chinese),
        );
    }
    m.insert(
        "label.container.cache.local_volumes",
        ("local volumes", "本地卷"),
    );
    m.insert(
        "label.container.cache.build_cache",
        ("build cache", "构建缓存"),
    );
    m.insert(
        "msg.container.doctor_conclusion",
        ("selected {runtime}: {status}", "已选择 {runtime}：{status}"),
    );
    m.insert(
        "msg.container.builder_status",
        ("Buildx builder: {status}", "Buildx 构建器：{status}"),
    );
    for (key, english, chinese) in [
        (
            "label.container.doctor.client_version",
            "client version",
            "客户端版本",
        ),
        (
            "label.container.doctor.server_version",
            "server version",
            "服务端版本",
        ),
        (
            "label.container.doctor.context_kind",
            "context kind",
            "上下文类型",
        ),
        (
            "label.container.doctor.daemon_os",
            "daemon OS",
            "守护进程操作系统",
        ),
        (
            "label.container.doctor.daemon_architecture",
            "daemon architecture",
            "守护进程架构",
        ),
        (
            "label.container.doctor.rootless",
            "rootless",
            "无 root 模式",
        ),
        (
            "label.container.doctor.desktop",
            "Docker Desktop",
            "Docker 桌面版",
        ),
        (
            "label.container.doctor.containerd_version",
            "containerd version",
            "containerd 版本",
        ),
        (
            "label.container.doctor.ctr_client_version",
            "ctr client version",
            "ctr 客户端版本",
        ),
        (
            "label.container.doctor.ctr_server_version",
            "ctr server version",
            "ctr 服务端版本",
        ),
        (
            "label.container.doctor.config_version",
            "config version",
            "配置版本",
        ),
        (
            "label.container.doctor.config_path_configured",
            "registry config path configured",
            "已配置 Registry config_path",
        ),
        (
            "label.container.doctor.legacy_registry",
            "legacy registry settings",
            "旧版 Registry 设置",
        ),
        (
            "label.container.doctor.buildx_version",
            "Buildx version",
            "Buildx 版本",
        ),
        (
            "label.container.doctor.driver",
            "builder driver",
            "构建器驱动",
        ),
        (
            "label.container.doctor.node_version",
            "BuildKit version",
            "BuildKit 版本",
        ),
        ("label.container.doctor.endpoint", "endpoint", "端点"),
        ("label.container.doctor.platforms", "platforms", "平台"),
        ("label.container.yes", "yes", "是"),
        ("label.container.no", "no", "否"),
        ("label.container.unknown", "unknown", "未知"),
        ("label.container.context.local", "local", "本地"),
        ("label.container.context.remote", "remote", "远程"),
        (
            "label.container.context.rootless",
            "rootless",
            "无 root 模式",
        ),
        (
            "label.container.context.desktop",
            "Docker Desktop",
            "Docker 桌面版",
        ),
        ("label.container.driver.docker", "docker", "docker 驱动"),
        (
            "label.container.driver.docker_container",
            "docker-container",
            "docker-container 驱动",
        ),
        (
            "label.container.driver.kubernetes",
            "kubernetes",
            "kubernetes 驱动",
        ),
        ("label.container.driver.remote", "remote", "远程驱动"),
        ("label.container.driver.cloud", "cloud", "云驱动"),
        ("label.container.node.running", "running", "运行中"),
        ("label.container.node.stopped", "stopped", "已停止"),
        ("label.container.node.inactive", "inactive", "未活动"),
        ("label.container.node.error", "error", "错误"),
        ("label.container.legacy.auths", "auths", "认证配置"),
        ("label.container.legacy.configs", "configs", "主机配置"),
        ("label.container.legacy.mirrors", "mirrors", "镜像源"),
    ] {
        m.insert(key, (english, chinese));
    }
    m.insert(
        "msg.container.doctor.mirror",
        ("mirror {order}: {origin}", "镜像源 {order}：{origin}"),
    );
    m.insert(
        "msg.container.doctor.node",
        ("node {ordinal}: {status}", "节点 {ordinal}：{status}"),
    );
    m.insert(
        "msg.container.doctor.details_unavailable",
        ("runtime details unavailable", "运行时详情不可用"),
    );
    m.insert(
        "msg.container.cache_conclusion",
        (
            "{runtime} native cache: {status}",
            "{runtime} 原生缓存：{status}",
        ),
    );
    m.insert(
        "msg.container.cache_totals",
        (
            "total {total}; reclaimable {reclaimable}",
            "总计 {total}；可回收 {reclaimable}",
        ),
    );
    m.insert(
        "msg.container.cache_record",
        (
            "{count} objects, {active} active, {total} total, {reclaimable} reclaimable",
            "{count} 个对象，{active} 个活跃，总计 {total}，可回收 {reclaimable}",
        ),
    );
    m.insert(
        "msg.container.cache_unsupported_hint",
        (
            "containerd has no stable aggregate cache-status interface; no private store was scanned",
            "containerd 没有稳定的聚合缓存状态接口；未扫描任何私有存储目录",
        ),
    );
    m.insert(
        "msg.container.registry_conclusion",
        (
            "registry {registry}: {status}",
            "Registry {registry}：{status}",
        ),
    );
    m.insert(
        "msg.container.registry_api",
        (
            "OCI Distribution API: {status}",
            "OCI Distribution API：{status}",
        ),
    );
    m.insert(
        "msg.container.registry_manifest",
        ("manifest: {status}", "Manifest：{status}"),
    );
    m.insert(
        "msg.container.registry_mirror",
        (
            "mirror {order} {origin}: {status}",
            "镜像 {order} {origin}：{status}",
        ),
    );
    m.insert(
        "msg.container.registry_mirror_benchmark",
        (
            "mirror {order} {origin}: {status}; layer {blob}; {elapsed_ms} ms; rank {rank}",
            "镜像 {order} {origin}：{status}；分层 {blob}；{elapsed_ms} 毫秒；排名 {rank}",
        ),
    );
    m.insert(
        "msg.container.mirror_plan_conclusion",
        (
            "{runtime} mirror plan: {applicability}",
            "{runtime} 镜像计划：{applicability}",
        ),
    );
    m.insert(
        "msg.container.mirror_plan_id",
        ("plan id: {plan_id}", "计划 ID：{plan_id}"),
    );
    m.insert(
        "msg.container.mirror_plan_summary",
        (
            "{changes} change(s), {candidates} candidate file(s), activation {activation}",
            "{changes} 项变更，{candidates} 个候选文件，激活要求 {activation}",
        ),
    );
    m.insert(
        "msg.container.mirror_apply_success",
        (
            "native mirror configuration written atomically: {path}",
            "已原子写入原生镜像配置：{path}",
        ),
    );
    m.insert(
        "msg.container.mirror_apply_activation",
        (
            "activation still required: {activation}",
            "仍需执行激活动作：{activation}",
        ),
    );
    m.insert(
        "msg.container.mirror_apply_backup",
        ("backup: {path}", "备份：{path}"),
    );
    m.insert(
        "prompt.container_mirror_apply",
        (
            "Apply verified native mirror plan {plan_id}?",
            "应用已验证的原生镜像计划 {plan_id}？",
        ),
    );
    m.insert(
        "msg.container.prune_preview",
        ("Native prune preview", "原生清理预览"),
    );
    m.insert(
        "msg.container.prune_preview_id",
        ("preview id: {preview_id}", "预览 ID：{preview_id}"),
    );
    m.insert(
        "msg.container.prune_owner_scope",
        (
            "owner {owner}; scope {scope}",
            "所有者 {owner}；范围 {scope}",
        ),
    );
    m.insert(
        "msg.container.prune_target",
        ("target {kind}: {name}", "目标 {kind}：{name}"),
    );
    m.insert(
        "msg.container.prune_warning",
        (
            "warning: this may remove native state created outside osdk",
            "警告：这可能移除由 osdk 之外工具创建的原生状态",
        ),
    );
    m.insert(
        "msg.container.prune_unsupported",
        (
            "containerd native prune is unsupported: no stable aggregate prune interface exists",
            "不支持 containerd 原生清理：不存在稳定的聚合清理接口",
        ),
    );
    m.insert(
        "label.container.prune_owner.docker_engine",
        ("Docker Engine", "Docker 引擎"),
    );
    m.insert(
        "label.container.prune_owner.buildkit_builder",
        ("BuildKit builder", "BuildKit 构建器"),
    );
    m.insert(
        "label.container.prune_owner.containerd",
        ("containerd", "containerd 运行时"),
    );
    m.insert(
        "label.container.prune_scope.dangling_images",
        ("dangling images", "dangling 镜像"),
    );
    m.insert(
        "label.container.prune_scope.build_cache",
        ("unused build cache", "未使用的构建缓存"),
    );
    m.insert(
        "label.container.prune_target.docker_context",
        ("Docker context", "Docker 上下文"),
    );
    m.insert(
        "label.container.prune_target.buildx_builder",
        ("Buildx builder", "Buildx 构建器"),
    );
    m.insert(
        "prompt.container_prune",
        (
            "Execute native prune preview {preview_id}?",
            "执行原生清理预览 {preview_id}？",
        ),
    );
    m.insert(
        "err.container.registry_offline",
        (
            "container registry testing is unavailable in offline mode",
            "离线模式下不能测试容器 Registry",
        ),
    );
    m.insert(
        "err.container.registry_transport",
        (
            "could not create the anonymous registry transport: {error}",
            "无法创建匿名 Registry 传输：{error}",
        ),
    );
    m.insert(
        "err.container.invalid_registry",
        (
            "invalid container registry (expected a host name with optional port)",
            "容器 Registry 无效（应为主机名，可带端口）",
        ),
    );
    m.insert(
        "err.container.image_registry_mismatch",
        (
            "image must belong to registry {registry}",
            "镜像必须属于 Registry {registry}",
        ),
    );
    m.insert(
        "err.container.invalid_platform",
        (
            "invalid OCI platform (expected OS/ARCH[/VARIANT])",
            "OCI 平台无效（应为 OS/ARCH[/VARIANT]）",
        ),
    );
    m.insert(
        "err.container.registry_not_configured",
        (
            "no container mirror policy is configured for registry {registry}",
            "Registry {registry} 未配置容器镜像策略",
        ),
    );
    m.insert(
        "err.container.mirror_image_required",
        (
            "--image is required to verify mirrors for registries without a built-in benchmark",
            "没有内置基准镜像的 Registry 必须指定 --image 才能验证镜像源",
        ),
    );
    m.insert(
        "err.container.no_verified_mirror",
        (
            "no mirror passed manifest-equivalence and bounded layer checks",
            "没有镜像源通过 Manifest 等价性与有界分层检查",
        ),
    );
    m.insert(
        "err.container.docker_config_validation",
        (
            "Docker daemon rejected the generated mirror configuration",
            "Docker daemon 拒绝了生成的镜像配置",
        ),
    );
    m.insert(
        "err.container.doctor_check_failed",
        (
            "container doctor check did not report every inspected component as healthy",
            "容器 doctor 检查未将所有已检查组件报告为健康",
        ),
    );
    m.insert(
        "err.container.cache_check_failed",
        ("native cache check is not available", "原生缓存检查不可用"),
    );
    m.insert(
        "err.container.registry_check_failed",
        (
            "container registry check is not healthy",
            "容器 Registry 检查不健康",
        ),
    );
    m.insert(
        "err.container.mirror_plan_not_ready",
        (
            "the generated native mirror plan is not safe for automatic application",
            "生成的原生镜像计划不满足安全自动应用条件",
        ),
    );
    m.insert(
        "err.container.accept_plan_required",
        (
            "--yes requires --accept-plan {plan_id}",
            "--yes 要求同时传入 --accept-plan {plan_id}",
        ),
    );
    m.insert(
        "err.container.accept_plan_mismatch",
        (
            "--accept-plan does not match the generated plan; expected {plan_id}",
            "--accept-plan 与本次生成的计划不匹配；应为 {plan_id}",
        ),
    );
    m.insert(
        "err.container.accept_plan_requires_yes",
        (
            "--accept-plan is only valid with --yes",
            "--accept-plan 只能与 --yes 一起使用",
        ),
    );
    m.insert(
        "err.container.mirror_plan_changed",
        (
            "native target or input changed before application; review fresh plan {plan_id}",
            "应用前原生目标或输入已变化；请审阅新计划 {plan_id}",
        ),
    );
    m.insert(
        "err.container.containerd_main_config_runtime",
        (
            "--containerd-main-config requires --runtime containerd",
            "--containerd-main-config 要求使用 --runtime containerd",
        ),
    );
    m.insert(
        "err.container.containerd_main_config_already_configured",
        (
            "--containerd-main-config is only valid when the discovered containerd config_path is absent",
            "仅当发现的 containerd config_path 缺失时才能使用 --containerd-main-config",
        ),
    );
    m.insert(
        "err.container.builder_runtime",
        (
            "--builder requires --runtime buildkit",
            "--builder 要求使用 --runtime buildkit",
        ),
    );
    m.insert(
        "err.container.native_config_snapshot",
        (
            "could not safely inspect native configuration {path}",
            "无法安全检查原生配置 {path}",
        ),
    );
    m.insert(
        "err.container.invalid_builder",
        (
            "invalid Buildx builder name (use `auto` or a safe ASCII name)",
            "Buildx 构建器名称无效（请使用 `auto` 或安全的 ASCII 名称）",
        ),
    );
    m.insert(
        "err.container.pull_offline",
        (
            "native container pull is unavailable in offline mode",
            "离线模式下不能执行原生容器拉取",
        ),
    );
    m.insert(
        "err.container.pull_unavailable",
        (
            "no native runtime can pull images (docker: {docker}; containerd: {containerd})",
            "没有可拉取镜像的原生运行时（docker：{docker}；containerd：{containerd}）",
        ),
    );
    m.insert(
        "err.container.invalid_containerd_target",
        (
            "the platform-default containerd target is invalid",
            "平台默认 containerd 目标无效",
        ),
    );
    m.insert(
        "err.container.containerd_pull_selectors_required",
        (
            "containerd pull requires both --address and --namespace",
            "containerd 拉取要求同时提供 --address 与 --namespace",
        ),
    );
    m.insert(
        "err.container.containerd_selectors_runtime",
        (
            "--address and --namespace are valid only when containerd is selected",
            "--address 与 --namespace 仅在选中 containerd 时有效",
        ),
    );
    m.insert(
        "err.container.native_spawn",
        (
            "could not start the selected native operation: {error}",
            "无法启动选中的原生操作：{error}",
        ),
    );
    m.insert(
        "err.container.prune_selector_runtime",
        (
            "containerd prune is unsupported and does not accept selectors or execution flags",
            "不支持 containerd 清理，且不接受目标选择器或执行参数",
        ),
    );
    m.insert(
        "err.container.prune_unsupported",
        (
            "containerd has no stable aggregate native prune interface",
            "containerd 没有稳定的聚合原生清理接口",
        ),
    );
    m.insert(
        "err.container.prune_docker_scope",
        (
            "--runtime docker supports only --scope images",
            "--runtime docker 仅支持 --scope images",
        ),
    );
    m.insert(
        "err.container.prune_buildkit_scope",
        (
            "--runtime buildkit supports only --scope build-cache",
            "--runtime buildkit 仅支持 --scope build-cache",
        ),
    );
    m.insert(
        "err.container.prune_builder_runtime",
        (
            "--builder requires --runtime buildkit",
            "--builder 要求使用 --runtime buildkit",
        ),
    );
    m.insert(
        "err.container.prune_context_runtime",
        (
            "--context requires --runtime docker",
            "--context 要求使用 --runtime docker",
        ),
    );
    m.insert(
        "err.container.invalid_docker_context",
        ("invalid Docker context name", "Docker context 名称无效"),
    );
    m.insert(
        "err.container.docker_context_unavailable",
        (
            "could not discover one exact Docker context for native prune",
            "无法为原生清理发现一个精确的 Docker context",
        ),
    );
    m.insert(
        "err.container.docker_context_mismatch",
        (
            "Docker context discovery did not return the requested context",
            "Docker context 发现结果与请求目标不一致",
        ),
    );
    m.insert(
        "err.container.prune_builder_unavailable",
        (
            "could not discover one exact Buildx builder for native prune ({status})",
            "无法为原生清理发现一个精确的 Buildx 构建器（{status}）",
        ),
    );
    m.insert(
        "err.container.prune_target_identity",
        (
            "native prune target has no complete secret-safe endpoint identity",
            "原生清理目标缺少完整且敏感信息安全的 endpoint 身份",
        ),
    );
    m.insert(
        "err.container.prune_docker_endpoint_unsupported",
        (
            "Docker prune execution requires a direct local unix or named-pipe endpoint without context TLS material",
            "Docker 清理执行要求直接本地 unix 或 named-pipe endpoint，且不能依赖 context TLS 材料",
        ),
    );
    m.insert(
        "err.container.prune_buildkit_execute_unsupported",
        (
            "BuildKit prune is preview-only because a mutable builder name cannot be pinned atomically for execution",
            "BuildKit 清理仅支持预览，因为可变 builder 名称无法为执行提供原子固定目标",
        ),
    );
    m.insert(
        "err.container.prune_preview_mismatch",
        (
            "--accept-preview must exactly match the current preview id {preview_id}",
            "--accept-preview 必须与当前预览 ID {preview_id} 完全一致",
        ),
    );
    m.insert(
        "label.npm_lock_graph",
        ("locked npm graph for {tool}", "{tool} 的 npm 锁定依赖图"),
    );

    // ---- user-visible tracing logs (info!/warn!) --------------------------
    // Structured fields (url/source/attempt/...) stay as machine-readable
    // fields; only the human message is localized. debug!/trace! stay English.
    m.insert(
        "log.checksum_verified",
        ("checksum verified", "校验和已验证"),
    );
    m.insert(
        "log.signature_verified",
        ("signature verified (minisign)", "签名已验证（minisign）"),
    );
    m.insert(
        "log.self_checksum_missing",
        (
            "the release published no usable SHA256SUMS entry; the download was not verified",
            "该发行版没有可用的 SHA256SUMS 条目；本次下载未经校验",
        ),
    );
    m.insert(
        "log.rustup_dist_server",
        ("rustup dist server", "rustup 分发服务器"),
    );
    m.insert(
        "log.download_failover",
        (
            "download failed, trying next source: {err}",
            "下载失败，尝试下一个源：{err}",
        ),
    );
    m.insert(
        "log.index_fetch_failover",
        (
            "index fetch failed, trying next: {err}",
            "索引获取失败，尝试下一个：{err}",
        ),
    );
    m.insert(
        "log.go_index_fetch_failed",
        ("go index fetch failed: {err}", "go 索引获取失败：{err}"),
    );
    m.insert(
        "log.binary_download_failed",
        ("binary download failed: {err}", "二进制下载失败：{err}"),
    );
    m.insert(
        "log.github_static_catalog",
        (
            "catalog-url is configured; resolving only within the pinned catalog, without checking live GitHub Releases",
            "已配置 catalog-url；只在固定 catalog 内解析版本，不查询在线 GitHub Releases",
        ),
    );
    m.insert(
        "err.github_static_catalog_version",
        (
            "no matching static catalog release; catalog-url restricts version resolution to the pinned catalog. Update the catalog and its digest, or remove catalog-url and catalog-sha256 from the tool configuration to query live GitHub Releases",
            "静态 catalog 中没有匹配版本；catalog-url 将版本解析限定在固定 catalog 内。请更新 catalog 及其摘要，或从工具配置中同时移除 catalog-url 和 catalog-sha256，以查询在线 GitHub Releases",
        ),
    );
    m.insert(
        "log.github_public_fallback",
        (
            "GitHub API quota exhausted; using best-effort public release metadata (recent, public releases only)",
            "GitHub API 配额已耗尽；改用尽力而为的公开 Release 元数据（仅近期公开 Release）",
        ),
    );

    // ---- doctor -----------------------------------------------------------
    m.insert("doctor.title", ("osdk doctor", "osdk 诊断"));
    m.insert("doctor.same_fs_ok", ("hardlinks OK", "硬链接可用"));
    m.insert(
        "doctor.same_fs_no",
        ("will fall back to copy", "将回退为复制"),
    );
    m.insert(
        "doctor.proxy_env",
        ("environment proxy in use", "使用环境变量代理"),
    );
    m.insert(
        "doctor.proxy_win_ignored",
        (
            "Windows system proxy is ON but osdk ignores it",
            "Windows 系统代理已开启，但 osdk 不会使用它",
        ),
    );
    m.insert(
        "doctor.proxy_hint",
        (
            "osdk reads only HTTPS_PROXY/HTTP_PROXY/ALL_PROXY; set one to use this proxy, e.g. $env:HTTPS_PROXY='http://127.0.0.1:7897'",
            "osdk 只读取 HTTPS_PROXY/HTTP_PROXY/ALL_PROXY；要走该代理请设置其中一个，例如 $env:HTTPS_PROXY='http://127.0.0.1:7897'",
        ),
    );
    m.insert("doctor.proxy_none", ("no proxy configured", "未配置代理"));
    m.insert(
        "doctor.verify_title",
        ("  verifying installed files", "  正在校验已安装文件"),
    );
    m.insert("doctor.verify_item_ok", ("ok", "正常"));
    m.insert(
        "doctor.verify_manifest_mismatch",
        (
            "{field} mismatch (expected {expected}, found {actual})",
            "{field} 不匹配（安装值为 {expected}，清单中为 {actual}）",
        ),
    );
    m.insert(
        "doctor.verify_item_drift",
        ("{count} changed", "{count} 处变化"),
    );
    m.insert(
        "doctor.verify_drifted",
        (
            "no longer matches what osdk installed",
            "与 osdk 安装时的内容已不一致",
        ),
    );
    m.insert(
        "doctor.verify_more",
        ("and {count} more", "还有 {count} 处"),
    );
    m.insert(
        "doctor.verify_no_manifest",
        (
            "no manifest recorded, cannot verify",
            "没有安装清单，无法校验",
        ),
    );
    m.insert(
        "doctor.verify_summary",
        (
            "checked {checked} install(s), {drifted} changed",
            "已检查 {checked} 个安装，{drifted} 个发生变化",
        ),
    );
    m.insert(
        "doctor.verify_hint",
        (
            "reinstall to restore (a plain install skips what is already there):",
            "重装即可恢复（普通 install 会跳过已存在的安装）：",
        ),
    );

    // ---- errors -----------------------------------------------------------
    m.insert(
        "err.unknown_backend",
        ("`{name}` is not a known backend", "`{name}` 不是已知的后端"),
    );
    m.insert(
        "err.not_installed",
        ("{tool}@{ver} is not installed", "{tool}@{ver} 尚未安装"),
    );
    m.insert(
        "err.no_usable_source",
        (
            "no usable source for `{tool}`: all {tried} candidate(s) failed or were unreachable",
            "`{tool}` 没有可用的源：全部 {tried} 个候选源均失败或不可达",
        ),
    );
    m.insert(
        "err.reinstall_target",
        (
            "Cannot replace a linked or non-directory install root.",
            "安装目录是链接或非目录文件，无法替换。",
        ),
    );
    m.insert(
        "err.reinstall_restore",
        (
            "Could not restore installation ({error}). Previous installation retained at {path}.",
            "恢复安装失败（{error}）。原安装保留在 {path}。",
        ),
    );
    m.insert(
        "err.install_in_progress",
        (
            "Cannot record {tool}@{version} while installation is in progress. Retry after installation finishes.",
            "{tool}@{version} 正在安装，暂时无法写入锁文件。请等安装完成后重试。",
        ),
    );
    m.insert(
        "err.install_incomplete",
        (
            "Cannot confirm that {tool}@{version} finished installing (.osdk-complete). An interrupted replacement can leave the old version under .osdk-reinstall-*/previous. Check there before reinstalling.",
            "无法确认 {tool}@{version} 已安装完成（.osdk-complete）。若重装中断，旧版本可能保留在 .osdk-reinstall-*/previous 中。请检查备份后再重装。",
        ),
    );
    m.insert(
        "err.invalid_install_lock",
        (
            "The version lock must be a regular file.",
            "版本锁必须是普通文件。",
        ),
    );
    m.insert(
        "err.receipt_mismatch",
        (
            "Cannot verify .osdk-artifact.json against the install manifest. Reinstall the affected tool with osdk install --force TOOL@VERSION and retry.",
            "无法按安装清单核对 .osdk-artifact.json。请用 osdk install --force 工具名@版本 重装后重试。",
        ),
    );
    m.insert(
        "err.receipt_too_large",
        (
            "The artifact receipt exceeds 64 KiB.",
            "安装回执超过 64 KiB。",
        ),
    );
    m.insert(
        "err.archive_metadata_conflict",
        (
            "Archive contains a reserved install path: {name}",
            "归档包含安装程序保留的路径 {name}。",
        ),
    );
    m.insert(
        "err.node_archive_command",
        (
            "Cannot install node@{version}. The archive must provide a nonempty executable file at {command}.",
            "无法安装 node@{version}。归档中的 {command} 必须是非空的可执行文件。",
        ),
    );
    m.insert(
        "err.offline_artifact_cache_miss",
        (
            "offline artifact cache miss for {name}. To fetch it, run once without --offline (set OSDK_OFFLINE=false if needed).",
            "离线缓存中缺少 {name}。联网后去掉 --offline 再运行一次，必要时设置 OSDK_OFFLINE=false。",
        ),
    );
    m.insert(
        "err.offline_archive_retry",
        (
            "Could not extract cached archive {name}. Offline mode kept the file and did not download it again. If damaged, retry online without --offline (OSDK_OFFLINE=false).",
            "无法解压缓存归档 {name}。离线模式保留原文件，不会重新下载。如果归档损坏，联网后去掉 --offline 重试，必要时设置 OSDK_OFFLINE=false。",
        ),
    );
    m.insert(
        "err.offline_archive_check",
        (
            "Could not extract cached archive {name}. No replacement was downloaded. Check the archive, disk space and permissions.",
            "无法解压缓存归档 {name}。未重新下载，请检查归档内容、磁盘空间和写入权限。",
        ),
    );
    m.insert(
        "err.checksum_mismatch",
        (
            "checksum mismatch for {name}: expected {expected}, got {actual}",
            "{name} 校验和不匹配：期望 {expected}，实际 {actual}",
        ),
    );
    m.insert(
        "err.version_resolve",
        (
            "could not resolve version `{spec}` for `{tool}`",
            "无法为 `{tool}` 解析版本 `{spec}`",
        ),
    );
    m.insert(
        "err.unsupported_platform",
        (
            "unsupported platform: os={os}, arch={arch}",
            "不支持的平台：os={os}，arch={arch}",
        ),
    );
    m.insert(
        "err.confirmation_non_interactive",
        (
            "confirmation required in non-interactive mode for: {question}; rerun with --yes or OSDK_YES=true",
            "非交互模式需要确认：{question}；请使用 --yes 或 OSDK_YES=true 重新运行",
        ),
    );
    m.insert(
        "err.directory_required",
        (
            "`{path}` is not a directory. Set `{key}` to a directory path.",
            "`{path}` 不是目录。请将 `{key}` 设为目录路径。",
        ),
    );
    m.insert(
        "err.untrusted_config",
        (
            "project config is not trusted: {path}\nthese keys need review because they affect what runs on this machine:{requirements}\nreview them, then run `osdk --yes trust {path}` (or set OSDK_TRUSTED_CONFIG_PATHS). Declaring which tools or packages to install needs no trust on its own, except `cargo:` entries, whose build runs package code.",
            "项目配置尚未受信任：{path}\n以下键会影响本机实际执行的内容，需要你审阅：{requirements}\n请审阅后运行 `osdk --yes trust {path}`（或配置 OSDK_TRUSTED_CONFIG_PATHS）。仅声明安装哪些工具或包本身不需要信任，`cargo:` 条目除外：其编译会运行包里的代码。",
        ),
    );
    m.insert(
        "err.syspkg_invalid_keys",
        (
            "`[sys.pkg]` has {count} unusable package key(s); fix the config before planning or installing",
            "`[sys.pkg]` 有 {count} 个无法识别的包键，请先修正配置再做计划或安装",
        ),
    );
    m.insert(
        "msg.excluded_by_platform",
        (
            "(not for this platform: configured for {restriction})",
            "（不适用于当前平台：配置限定为 {restriction}）",
        ),
    );
    m.insert(
        "err.operand_split_by_shell",
        (
            "this looks like one tool expression that the shell split on an unquoted comma; quote the whole operand: '{operand}'",
            "这看起来是一个工具表达式被 shell 按未加引号的逗号拆开了；请给整个操作数加引号：'{operand}'",
        ),
    );
    m.insert(
        "err.tool_excluded_by_platform",
        (
            "tool `{tool}` is configured only for {restriction}, which does not match this machine; remove or widen that restriction to use it here",
            "工具 `{tool}` 在配置中仅限 {restriction}，与当前机器不匹配；如需在此使用，请移除或放宽该限制",
        ),
    );
    m.insert(
        "trust.reason.executes_code",
        (
            "can run arbitrary code on this machine during install",
            "安装过程中可能在本机执行任意代码",
        ),
    );
    m.insert(
        "trust.reason.builds_from_source",
        (
            "compiles the package during install, which runs its build scripts",
            "安装时会编译该包，从而运行它的构建脚本",
        ),
    );
    m.insert(
        "trust.reason.redirects_execution",
        (
            "decides which interpreter runs your tasks, so a task may not run what it says",
            "决定用什么解释器执行任务，任务的实际行为可能与写出来的不一致",
        ),
    );
    m.insert(
        "trust.reason.weakens_verification",
        (
            "weakens verification of installed artifacts, or redirects where they are downloaded from",
            "会削弱对安装产物的校验，或改变下载来源",
        ),
    );
    m.insert(
        "err.registry_test_unavailable",
        (
            "no dependency registry is available for {managers}",
            "以下包管理器没有可用的依赖 Registry：{managers}",
        ),
    );
    m.insert(
        "err.node_migrate_rolled_back",
        (
            "global package migration failed; restored the target Node package set",
            "全局包迁移失败；已恢复目标 Node 原有包集合",
        ),
    );
    m.insert(
        "err.node_migrate_rollback_failed",
        (
            "global package migration failed and rollback also failed",
            "全局包迁移失败，且回滚也失败",
        ),
    );
    m.insert(
        "err.python_not_found",
        (
            "no matching Python interpreter found",
            "未找到匹配的 Python 解释器",
        ),
    );
    m.insert(
        "err.invalid_opt",
        (
            "invalid --opt `{val}` (expected key=value)",
            "无效的 --opt `{val}`（应为 key=value）",
        ),
    );
    m.insert(
        "err.invalid_tool_request",
        ("invalid tool request `{val}`", "无效的工具请求 `{val}`"),
    );
    m.insert(
        "err.specify_exact",
        (
            "specify an exact version to uninstall (got `{spec}`)",
            "请指定要卸载的确切版本（收到 `{spec}`）",
        ),
    );
    m.insert(
        "err.npm_invalid_project_options",
        (
            "invalid project declaration for `{tool}`. Check its version and options.",
            "项目中的 `{tool}` 声明无效。请检查版本和选项。",
        ),
    );
    m.insert(
        "err.npm_conflicting_alias_options",
        (
            "conflicting project npm aliases for `{tool}`. Specify the intended alias.",
            "项目中指向 `{tool}` 的别名设置不一致。请指定要卸载的别名。",
        ),
    );
    m.insert(
        "err.npm_installed_globally",
        (
            "No verified isolated installation of {tool} matches this request. \
             The global installation is unchanged. --global targets the global installation.",
            "未找到符合本次请求且通过校验的 {tool} 隔离安装。全局安装未改动。--global 用于卸载全局安装。",
        ),
    );
    m.insert(
        "err.no_installed_match",
        (
            "no installed {tool} version matches `{spec}`",
            "没有匹配 `{spec}` 的已安装 {tool} 版本",
        ),
    );
    m.insert(
        "err.unknown_source",
        (
            "unknown source {id} for {tool} (see `osdk source list {tool}`)",
            "{tool} 的未知源 {id}（参见 `osdk source list {tool}`）",
        ),
    );
    m.insert(
        "err.npm_installer_invalid",
        (
            "invalid npm installer `{installer}` (expected auto|npm|pnpm)",
            "无效的 npm 安装器 `{installer}`（应为 auto|npm|pnpm）",
        ),
    );
    m.insert(
        "err.npm_scope_invalid",
        (
            "invalid npm tool scope `{scope}` (expected project|global)",
            "无效的 npm 工具作用域 `{scope}`（应为 project|global）",
        ),
    );
    m.insert(
        "err.npm_installer_option_type",
        (
            "npm installer option must be a string (auto|npm|pnpm)",
            "npm installer 选项必须是字符串（auto|npm|pnpm）",
        ),
    );
    m.insert(
        "err.npm_project_file_not_regular",
        (
            "{path} must be a regular file and must not be a symlink",
            "{path} 必须是常规文件且不能是符号链接",
        ),
    );
    m.insert(
        "err.npm_manager_lock_owner_conflict",
        (
            "{manifest} declares package manager `{manager}` but {lock} belongs to `{owner}`",
            "{manifest} 声明的包管理器为 `{manager}`，但 {lock} 属于 `{owner}`",
        ),
    );
    m.insert(
        "err.npm_declared_installer_unsupported",
        (
            "{source} declares unsupported npm-tool installer `{installer}`; expected npm or pnpm",
            "{source} 声明了不受支持的 npm 工具安装器 `{installer}`；应为 npm 或 pnpm",
        ),
    );
    m.insert(
        "err.npm_installer_lock_conflict",
        (
            "installer `{installer}` conflicts with {path} owned by `{owner}`",
            "安装器 `{installer}` 与属于 `{owner}` 的锁文件 {path} 冲突",
        ),
    );
    m.insert(
        "err.npm_project_lock_ambiguous",
        (
            "ambiguous npm project: multiple recognized lockfiles exist: {paths}",
            "npm 项目存在歧义：发现多个可识别的锁文件：{paths}",
        ),
    );
    m.insert(
        "err.npm_native_lock_parse",
        (
            "parsing npm lockfile {path}: {error}",
            "解析 npm 锁文件 {path} 失败：{error}",
        ),
    );
    m.insert(
        "err.npm_native_lock_version_numeric_required",
        (
            "{path} is missing a numeric lockfileVersion",
            "{path} 缺少数值类型的 lockfileVersion",
        ),
    );
    m.insert(
        "err.npm_native_lock_version_missing",
        (
            "{path} is missing lockfileVersion",
            "{path} 缺少 lockfileVersion",
        ),
    );
    m.insert(
        "err.npm_native_lock_version_malformed",
        (
            "{path} has malformed lockfileVersion",
            "{path} 的 lockfileVersion 格式错误",
        ),
    );
    m.insert(
        "err.npm_graph_lock_version_unsupported",
        (
            "{path} uses unsupported npm lockfileVersion {version}; expected 2 or 3",
            "{path} 使用了不受支持的 npm lockfileVersion {version}；应为 2 或 3",
        ),
    );
    m.insert(
        "err.npm_default_installer_invalid",
        (
            "invalid default npm installer `{installer}` (expected npm or pnpm)",
            "无效的默认 npm 安装器 `{installer}`（应为 npm 或 pnpm）",
        ),
    );
    m.insert(
        "err.npm_managed_npm_missing",
        (
            "managed npm executable was not found under {path}",
            "在 {path} 下未找到受管的 npm 可执行文件",
        ),
    );
    m.insert(
        "err.npm_native_install_failed",
        (
            "`{command}` failed with exit status {status}: {stderr}",
            "`{command}` 执行失败，退出状态 {status}：{stderr}",
        ),
    );
    m.insert(
        "err.npm_native_install_timeout",
        (
            "`{command}` did not finish within {seconds} seconds",
            "`{command}` 未在 {seconds} 秒内完成",
        ),
    );
    m.insert(
        "err.npm_native_install_spawn_failed",
        ("could not run `{command}`", "无法执行 `{command}`"),
    );
    m.insert(
        "err.package_manager_manifest_read",
        (
            "reading package-manager manifest {path}: {error}",
            "读取包管理器清单 {path} 失败：{error}",
        ),
    );
    m.insert(
        "err.package_manager_manifest_parse",
        (
            "parsing package-manager manifest {path}: {error}",
            "解析包管理器清单 {path} 失败：{error}",
        ),
    );
    m.insert(
        "err.package_manager_field_type",
        (
            "{path} packageManager must be a string",
            "{path} 中的 packageManager 必须是字符串",
        ),
    );
    m.insert(
        "err.package_manager_dev_engines_empty",
        (
            "{path} devEngines.packageManager must not be an empty array",
            "{path} 中的 devEngines.packageManager 不能为空数组",
        ),
    );
    m.insert(
        "err.package_manager_name_missing",
        (
            "{path} devEngines.packageManager is missing name",
            "{path} 中的 devEngines.packageManager 缺少 name",
        ),
    );
    m.insert(
        "err.package_manager_version_missing",
        (
            "{path} devEngines.packageManager is missing version",
            "{path} 中的 devEngines.packageManager 缺少 version",
        ),
    );
    m.insert(
        "msg.deps_owner_disabled",
        (
            "{provider} is disabled by deps.disable.",
            "deps.disable 已禁用 {provider}。",
        ),
    );
    m.insert(
        "msg.deps_suggest_provider",
        (
            "enable in osdk.toml: [deps.{provider}]",
            "在 osdk.toml 中启用 [deps.{provider}]",
        ),
    );
    m.insert(
        "msg.deps_check_owner",
        (
            "Check the manifest and native lockfiles before choosing a provider.",
            "请核对清单和原生锁文件后再选择包管理器。",
        ),
    );
    m.insert(
        "err.deps_unknown_manager",
        (
            "{path}#packageManager names an unsupported package manager",
            "{path}#packageManager 指定了不支持的包管理器",
        ),
    );
    m.insert(
        "err.package_manager_declaration_invalid",
        (
            "{path} packageManager must be `<manager>@<exact-version>`",
            "{path} 中的 packageManager 必须为 `<manager>@<exact-version>`",
        ),
    );
    m.insert(
        "err.package_manager_unsupported",
        (
            "{path} has unsupported package manager `{manager}`",
            "{path} 使用了不受支持的包管理器 `{manager}`",
        ),
    );
    m.insert(
        "err.package_manager_name_invalid",
        (
            "{path} has invalid package manager name `{manager}`",
            "{path} 中的包管理器名称 `{manager}` 无效",
        ),
    );
    m.insert(
        "err.package_manager_version_not_exact",
        (
            "{path} package manager `{manager}` requires an exact semver without URL/hash suffix: `{version}`",
            "{path} 中的包管理器 `{manager}` 必须使用不含 URL/hash 后缀的精确 semver：`{version}`",
        ),
    );
    m.insert(
        "err.npm_managed_node_dependency_required",
        (
            "npm tools require a managed Node dependency",
            "npm 工具需要受管的 Node 依赖",
        ),
    );
    m.insert(
        "err.npm_package_backend_invalid",
        (
            "invalid npm package backend `{package}`",
            "无效的 npm 包后端 `{package}`",
        ),
    );
    m.insert(
        "err.shim_generation_conflict",
        (
            "refusing to generate managed shim `{name}` because it is provided by multiple installed tools: {owners}",
            "拒绝生成受管 shim `{name}`，因为多个已安装工具均提供该命令：{owners}",
        ),
    );
    m.insert(
        "err.shim_managed_node_required",
        (
            "`{tool}` requires a managed Node installation",
            "`{tool}` 需要受管的 Node 安装",
        ),
    );
    m.insert(
        "err.shim_dynamic_route_conflict",
        (
            "refusing to route `{tool}` because multiple installed tools provide it: {owners}",
            "拒绝路由 `{tool}`，因为多个已安装工具均提供该命令：{owners}",
        ),
    );
    m.insert(
        "err.npm_allow_builds_invalid",
        (
            "allow_builds must be a boolean or a non-empty package list",
            "allow_builds 必须是布尔值或非空包列表",
        ),
    );
    m.insert(
        "err.npm_global_registry_isolation",
        (
            "cannot safely isolate global {manager} install: registry preflight passed through ({reason}). To pick the registry for global installs yourself, set `[registries.npm] default = \"<url>\"` and `[settings.precedence] npm = \"osdk\"` in {config}",
            "无法安全隔离全局 {manager} 安装：Registry 预检要求透传（{reason}）。要自己指定全局安装用的源，在 {config} 里写 `[registries.npm] default = \"<地址>\"` 和 `[settings.precedence] npm = \"osdk\"`",
        ),
    );
    m.insert(
        "err.npm_global_registry_auth",
        (
            "registry {url} refused the anonymous request: global {manager} installs are isolated and do not send the credentials in your npm configuration. To install from another registry, set `[registries.npm] default = \"<url>\"` and `[settings.precedence] npm = \"osdk\"` in {config}",
            "源 {url} 拒绝了匿名请求：全局 {manager} 安装是隔离的，不带 npm 配置里的凭据。要换一个源，在 {config} 里写 `[registries.npm] default = \"<地址>\"` 和 `[settings.precedence] npm = \"osdk\"`",
        ),
    );
    m.insert(
        "err.npm_lock_graph_option_missing",
        (
            "locked npm graph is missing private option `{key}`",
            "npm 锁定依赖图缺少内部选项 `{key}`",
        ),
    );
    m.insert(
        "err.npm_lock_graph_identity_mismatch",
        (
            "locked npm graph identity mismatch: expected {expected_tool} for package {expected_package}, got {actual_tool} for package {actual_package}",
            "npm 锁定依赖图身份不匹配：期望工具 {expected_tool} 对应包 {expected_package}，实际为工具 {actual_tool} 对应包 {actual_package}",
        ),
    );
    m.insert(
        "err.npm_lock_graph_format_unsupported",
        (
            "unsupported locked npm graph format `{format}` for {tool}; expected {expected}",
            "{tool} 使用了不支持的 npm 锁定依赖图格式 `{format}`；期望 {expected}",
        ),
    );
    m.insert(
        "err.npm_lock_graph_digest_invalid",
        (
            "locked npm graph for {tool} has an invalid SHA-256 digest",
            "{tool} 的 npm 锁定依赖图包含无效的 SHA-256 摘要",
        ),
    );
    m.insert(
        "err.npm_lock_graph_tool_mismatch",
        (
            "cannot prepare npm lock graph for {expected} using resolved tool {actual}",
            "无法使用已解析工具 {actual} 为 {expected} 准备 npm 锁定依赖图",
        ),
    );
    m.insert(
        "err.npm_lock_graph_not_produced",
        (
            "npm did not produce a lock graph for {package}@{version}",
            "npm 未能为 {package}@{version} 生成锁定依赖图",
        ),
    );
    m.insert(
        "err.npm_install_package_missing",
        (
            "npm install did not materialize {package} under {path}",
            "npm 安装未在 {path} 下生成 {package}",
        ),
    );
    m.insert(
        "err.npm_install_bin_dir_missing",
        (
            "npm install did not produce node_modules/.bin for {package}",
            "npm 安装未为 {package} 生成 node_modules/.bin",
        ),
    );
    m.insert(
        "err.npm_offline_lock_graph_required",
        (
            "cannot install {tool}@{version} offline without a locked npm dependency graph; run `osdk lock` online first",
            "没有 npm 锁定依赖图，无法离线安装 {tool}@{version}；请先联网运行 `osdk lock`",
        ),
    );
    m.insert(
        "err.npm_package_sri_missing",
        (
            "npm package {package}@{version} has no supported SRI checksum",
            "npm 包 {package}@{version} 没有受支持的 SRI 校验和",
        ),
    );
    m.insert(
        "err.npm_dynamic_no_validated_executables",
        (
            "dynamic npm tool {tool} exposes no validated executables",
            "动态 npm 工具 {tool} 未提供任何已验证的可执行文件",
        ),
    );
    m.insert(
        "err.npm_dynamic_managed_node_required",
        (
            "dynamic npm tools require a managed Node installation",
            "动态 npm 工具需要受管的 Node 安装",
        ),
    );
    m.insert(
        "err.managed_node_bin_dir_missing",
        (
            "managed Node {version} has no executable bin directory",
            "受管 Node {version} 没有可执行文件目录",
        ),
    );
    m.insert(
        "err.npm_bin_outside_install_root",
        (
            "bin `{name}` resolves outside install root {path}",
            "可执行文件 `{name}` 解析到了安装根目录 {path} 之外",
        ),
    );
    m.insert(
        "err.npm_bins_not_discovered",
        (
            "no executable bins discovered under {path}",
            "未在 {path} 下发现可执行文件",
        ),
    );
    m.insert(
        "err.npm_bin_target_unresolved",
        (
            "unable to resolve executable target for `{name}` in {path}",
            "无法解析 {path} 中 `{name}` 的可执行文件目标",
        ),
    );
    m.insert(
        "err.npm_lock_payload_read",
        (
            "reading npm lock payload {path}",
            "读取 npm 锁定载荷 {path}",
        ),
    );
    m.insert(
        "err.npm_project_manifest_identity_mismatch",
        (
            "npm project manifest does not pin {package}@{version}",
            "npm 项目清单未固定 {package}@{version}",
        ),
    );
    m.insert(
        "err.npm_project_manifest_build_policy_mismatch",
        (
            "npm project manifest build policy mismatch for {package}",
            "npm 项目清单中 {package} 的构建策略不匹配",
        ),
    );
    m.insert(
        "err.npm_graph_parse_invalid",
        (
            "invalid npm dependency graph at {path}: {error}",
            "{path} 中的 npm 依赖图无效：{error}",
        ),
    );
    m.insert(
        "err.npm_graph_root_missing",
        (
            "npm dependency graph is missing requested root package {package}",
            "npm 依赖图缺少请求的根包 {package}",
        ),
    );
    m.insert(
        "err.npm_graph_root_version_mismatch",
        (
            "npm dependency graph root version mismatch for {package}: expected {expected}, got {actual}",
            "npm 依赖图中根包 {package} 的版本不匹配：期望 {expected}，实际为 {actual}",
        ),
    );
    m.insert(
        "err.npm_graph_root_integrity_missing",
        (
            "npm dependency graph root package {package}@{version} has no integrity value",
            "npm 依赖图中的根包 {package}@{version} 缺少完整性校验值",
        ),
    );
    m.insert(
        "err.npm_graph_root_integrity_invalid",
        (
            "npm dependency graph root package {package}@{version} has invalid integrity",
            "npm 依赖图中根包 {package}@{version} 的完整性校验值无效",
        ),
    );
    m.insert(
        "err.npm_graph_root_source_mismatch",
        (
            "npm dependency graph root package {package}@{version} uses an unexpected source",
            "npm 依赖图中的根包 {package}@{version} 使用了非预期来源",
        ),
    );
    m.insert(
        "err.lock_npm_legacy_inline_regenerate",
        (
            "npm entry `{backend}` uses a legacy inline graph and must be regenerated",
            "npm 条目 `{backend}` 使用旧版内联依赖图，必须重新生成",
        ),
    );
    m.insert(
        "err.lockfile_not_utf8",
        (
            "lockfile {path} is not UTF-8",
            "锁文件 {path} 不是 UTF-8 编码",
        ),
    );
    m.insert(
        "err.lock_npm_installer_unsupported",
        (
            "unsupported npm installer `{installer}` in lock metadata",
            "锁元数据中的 npm 安装器 `{installer}` 不受支持",
        ),
    );
    m.insert(
        "err.lock_schema3_npm_artifact_forbidden",
        (
            "schema 3 npm entry `{backend}` for platform `{platform}` cannot carry a generic artifact receipt",
            "平台 `{platform}` 的 schema 3 npm 条目 `{backend}` 不能包含通用制品收据",
        ),
    );
    m.insert(
        "err.lock_schema3_npm_private_option_forbidden",
        (
            "schema 3 npm entry `{backend}` for platform `{platform}` cannot carry private option `{key}`",
            "平台 `{platform}` 的 schema 3 npm 条目 `{backend}` 不能包含内部选项 `{key}`",
        ),
    );
    m.insert(
        "err.lock_schema3_npm_metadata_missing",
        (
            "schema 3 npm entry `{backend}` on `{platform}` is missing npm metadata",
            "平台 `{platform}` 上的 schema 3 npm 条目 `{backend}` 缺少 npm 元数据",
        ),
    );
    m.insert(
        "err.lock_schema3_npm_legacy_metadata",
        (
            "schema 3 npm entry `{backend}` on `{platform}` uses legacy graph metadata",
            "平台 `{platform}` 上的 schema 3 npm 条目 `{backend}` 使用了旧版依赖图元数据",
        ),
    );
    m.insert(
        "err.lock_schema2_npm_schema3_metadata",
        (
            "schema 2 npm entry `{backend}` on `{platform}` uses schema 3 metadata",
            "平台 `{platform}` 上的 schema 2 npm 条目 `{backend}` 使用了 schema 3 元数据",
        ),
    );
    m.insert(
        "err.lock_npm_native_format_unsupported",
        (
            "unsupported native npm lock format `{format}` for `{backend}` and owner `{owner}`",
            "`{backend}` 的原生 npm 锁文件格式 `{format}` 不受支持，其所有者为 `{owner}`",
        ),
    );
    m.insert(
        "err.lock_npm_node_version_not_exact",
        (
            "npm entry `{backend}` has non-exact node version `{version}`; expected a complete semantic version",
            "npm 条目 `{backend}` 的 Node 版本 `{version}` 不精确；应为完整的语义版本",
        ),
    );
    m.insert(
        "err.lock_npm_native_metadata_missing",
        (
            "native npm lock metadata is missing `{key}`",
            "原生 npm 锁元数据缺少 `{key}`",
        ),
    );
    m.insert(
        "err.lock_schema2_npm_artifact_forbidden",
        (
            "schema 2 npm entry `{backend}` for platform `{platform}` cannot carry a generic artifact receipt",
            "平台 `{platform}` 的 schema 2 npm 条目 `{backend}` 不能包含通用制品收据",
        ),
    );
    m.insert(
        "err.lock_npm_package_mismatch",
        (
            "npm graph package mismatch for `{backend}` on `{platform}`: expected `{expected}`, got `{actual}`",
            "平台 `{platform}` 上 `{backend}` 的 npm 依赖图包不匹配：期望 `{expected}`，实际为 `{actual}`",
        ),
    );
    m.insert(
        "err.lock_npm_graph_format_unsupported",
        (
            "unsupported npm graph format `{format}` for `{backend}` on `{platform}`; expected `{expected}`",
            "平台 `{platform}` 上 `{backend}` 的 npm 依赖图格式 `{format}` 不受支持；期望 `{expected}`",
        ),
    );
    m.insert(
        "err.lock_npm_graph_path_unsafe_platform",
        (
            "unsafe npm graph path `{graph}` for `{backend}` on `{platform}`; expected `{expected}`",
            "平台 `{platform}` 上 `{backend}` 的 npm 依赖图路径 `{graph}` 不安全；期望 `{expected}`",
        ),
    );
    m.insert(
        "err.lock_npm_node_entry_required",
        (
            "npm entry `{backend}` on `{platform}` requires a locked `node` entry",
            "平台 `{platform}` 上的 npm 条目 `{backend}` 需要锁定的 `node` 条目",
        ),
    );
    m.insert(
        "err.lock_npm_node_version_mismatch",
        (
            "npm graph node version mismatch for `{backend}` on `{platform}`: expected `{expected}`, got `{actual}`",
            "平台 `{platform}` 上 `{backend}` 的 npm 依赖图 Node 版本不匹配：期望 `{expected}`，实际为 `{actual}`",
        ),
    );
    m.insert(
        "err.lock_npm_graph_missing",
        (
            "npm entry `{backend}` on `{platform}` is missing its dependency graph",
            "平台 `{platform}` 上的 npm 条目 `{backend}` 缺少依赖图",
        ),
    );
    m.insert(
        "err.lock_schema2_npm_legacy_inline",
        (
            "schema 2 npm entry `{backend}` on `{platform}` uses the legacy inline graph representation",
            "平台 `{platform}` 上的 schema 2 npm 条目 `{backend}` 使用了旧版内联依赖图表示",
        ),
    );
    m.insert(
        "err.lock_non_npm_graph_metadata",
        (
            "non-npm entry `{backend}` on `{platform}` cannot carry npm graph metadata",
            "平台 `{platform}` 上的非 npm 条目 `{backend}` 不能包含 npm 依赖图元数据",
        ),
    );
    m.insert(
        "err.lock_npm_graph_sha256_invalid",
        (
            "npm graph for `{backend}` has invalid SHA-256 `{sha256}`; expected exactly 64 lowercase hexadecimal characters",
            "`{backend}` 的 npm 依赖图包含无效的 SHA-256 `{sha256}`；应为恰好 64 个小写十六进制字符",
        ),
    );
    m.insert(
        "err.lock_npm_graph_path_unsafe",
        (
            "unsafe npm graph path `{graph}` for `{backend}`; expected `{expected}`",
            "`{backend}` 的 npm 依赖图路径 `{graph}` 不安全；期望 `{expected}`",
        ),
    );
    m.insert(
        "err.lock_npm_sidecar_read",
        (
            "reading npm graph sidecar {path}",
            "读取 npm 依赖图 sidecar {path}",
        ),
    );
    m.insert(
        "err.lock_npm_sidecar_checksum_mismatch",
        (
            "npm graph sidecar checksum mismatch for `{backend}`: expected {expected}, got {actual}",
            "`{backend}` 的 npm 依赖图 sidecar 校验和不匹配：期望 {expected}，实际为 {actual}",
        ),
    );
    m.insert(
        "err.lock_npm_sidecar_not_utf8",
        (
            "npm graph sidecar {path} is not UTF-8",
            "npm 依赖图 sidecar {path} 不是 UTF-8 编码",
        ),
    );
    m.insert(
        "err.lock_npm_graph_path_symlink",
        (
            "npm graph path contains symlink {path}",
            "npm 依赖图路径包含符号链接 {path}",
        ),
    );
    m.insert(
        "err.lock_npm_sidecar_symlink",
        (
            "npm graph sidecar cannot be a symlink: {path}",
            "npm 依赖图 sidecar 不能是符号链接：{path}",
        ),
    );
    m.insert(
        "err.file_size_limit_exceeded",
        (
            "file exceeds maximum size of {maximum} bytes",
            "文件超过 {maximum} 字节的大小上限",
        ),
    );
    m.insert(
        "err.lock_backend_id_unsafe",
        (
            "unsafe backend id `{backend}` in lockfile",
            "锁文件中的后端 id `{backend}` 不安全",
        ),
    );
    m.insert(
        "err.lock_version_unsafe",
        (
            "unsafe version `{version}` for `{backend}` in lockfile",
            "锁文件中 `{backend}` 的版本 `{version}` 不安全",
        ),
    );
    m.insert(
        "err.lock_artifact_filename_unsafe",
        (
            "unsafe artifact file name `{file_name}` for `{backend}` in lockfile",
            "锁文件中 `{backend}` 的制品文件名 `{file_name}` 不安全",
        ),
    );
    m.insert(
        "err.lock_artifact_subdir_unsafe",
        (
            "unsafe artifact subdirectory `{subdir}` for `{backend}` in lockfile",
            "锁文件中 `{backend}` 的制品子目录 `{subdir}` 不安全",
        ),
    );
    m.insert(
        "err.lock_schema1_npm_migration_requires_graph",
        (
            "schema 1 npm entry `{backend}` on `{platform}` cannot be migrated without a dependency graph; regenerate the lock",
            "平台 `{platform}` 上的 schema 1 npm 条目 `{backend}` 缺少依赖图，无法迁移；请重新生成锁文件",
        ),
    );
    m.insert(
        "err.lockfile_size_limit_exceeded",
        (
            "lockfile exceeds maximum size of {maximum} bytes",
            "锁文件超过 {maximum} 字节的大小上限",
        ),
    );
    m.insert(
        "err.lock_atomic_path_filename_missing",
        ("path has no file name: {path}", "路径缺少文件名：{path}"),
    );
    m.insert(
        "err.fs_directory_create",
        ("creating {path}", "创建目录 {path}"),
    );
    m.insert("err.fs_file_create", ("creating {path}", "创建文件 {path}"));
    m.insert("err.fs_file_write", ("writing {path}", "写入文件 {path}"));
    m.insert("err.fs_file_sync", ("syncing {path}", "同步文件 {path}"));
    m.insert(
        "err.fs_file_replace",
        ("replacing {path}", "替换文件 {path}"),
    );

    // ---- top-level help ---------------------------------------------------
    m.insert(
        "help.about",
        (
            "One SDK manager: unified version, dependency, and cache management for many SDKs",
            "统一的 SDK 管理器：为多种 SDK 提供统一的版本、依赖与缓存管理",
        ),
    );
    m.insert(
        "help.long_about",
        (
            "osdk installs and switches between versions of many SDKs (node, npm, pnpm, yarn, \
             java, python, rust, go, deno, bun, and any github:owner/repo release) across Windows, \
             macOS, and Linux.\n\nHighlights: content-addressed dedup across versions, unified \
             downstream package caches, automatic fastest-mirror selection with failover, and \
             immutable Hugging Face / ModelScope / Civitai model snapshots.",
            "osdk 可在 Windows、macOS 与 Linux 上安装并切换多种 SDK 的版本（node、npm、pnpm、\
             yarn、java、python、rust、go、deno、bun，以及任意 github:owner/repo 发布物）。\n\n特性：跨版本\
             内容寻址去重、统一的下游包缓存、自动选择最快镜像并支持故障转移，以及不可变的 Hugging Face / \
             ModelScope / Civitai 模型快照。",
        ),
    );

    // global flags
    m.insert(
        "help.flag.verbose",
        (
            "Increase verbosity (repeatable)",
            "提高日志详细程度（可重复）",
        ),
    );
    m.insert(
        "help.flag.quiet",
        ("Suppress progress output", "抑制进度输出"),
    );
    m.insert(
        "help.flag.jobs",
        (
            "Max concurrent downloads/installs",
            "并发下载/安装的最大数量",
        ),
    );
    m.insert(
        "help.flag.yes",
        ("Assume yes for prompts", "对提示默认回答“是”"),
    );
    m.insert(
        "help.flag.source",
        (
            "Prefer this source ID for this invocation. Other eligible sources may still be used",
            "本次调用优先使用指定的源 ID，仍可能使用其他符合条件的源",
        ),
    );
    m.insert(
        "help.flag.refresh_sources",
        (
            "Re-probe sources, ignoring cached speed results",
            "重新探测源，忽略缓存的测速结果",
        ),
    );
    m.insert(
        "help.flag.offline",
        (
            "Disable network access and use cached metadata/artifacts only",
            "禁用网络，仅使用缓存的元数据和制品",
        ),
    );
    m.insert(
        "help.flag.require_checksums",
        (
            "Reject artifacts that have no verifiable checksum",
            "拒绝没有可验证校验值的制品",
        ),
    );
    m.insert(
        "help.flag.attestations",
        (
            "GitHub artifact attestation policy: off|if-available|required",
            "GitHub 制品证明策略：off|if-available|required",
        ),
    );
    m.insert(
        "help.flag.prerelease",
        (
            "Pre-release policy: never|if-explicit|allow",
            "预发布版本策略：never|if-explicit|allow",
        ),
    );
    m.insert(
        "help.lock.about",
        (
            "Resolve exact project versions into osdk.lock",
            "将项目工具解析为精确版本并写入 osdk.lock",
        ),
    );
    m.insert(
        "help.outdated.about",
        (
            "Show requested tools whose latest resolution is not installed",
            "显示尚未安装最新匹配版本的工具",
        ),
    );
    m.insert(
        "help.upgrade.about",
        (
            "Upgrade configured tools and update the project or user lock",
            "升级配置中的工具并更新项目或用户 lock",
        ),
    );
    m.insert(
        "help.upgrade.flag.global",
        (
            "Upgrade user-global selections and their lock, ignoring the project; pass tool names, configured aliases or unique managed commands; use `use -g TOOL@VERSION` to change constraints",
            "按用户全局约束升级并更新用户 lock，忽略项目；传工具名、配置别名或归属唯一的受管命令，修改约束请用 `use -g TOOL@VERSION`",
        ),
    );
    m.insert(
        "help.exec.about",
        (
            "Run a command with one or more managed tools",
            "使用一个或多个托管工具运行命令",
        ),
    );
    m.insert(
        "help.exec.long",
        (
            "Install the requested tools if needed and run a command with their exact \
             environment.\n\nWithout --tool, run it with the environment an activated shell \
             would have in this directory, installing nothing. Use this where no shell hook \
             runs: IDE tasks, CI steps, scheduled jobs.\n\nEXAMPLES:\n  osdk exec --tool \
             node@22 -- node -v\n  osdk exec -- cargo build",
            "按需安装指定工具，并在它们的确切环境中运行命令。\n\n不带 --tool 时，使用激活的 \
             shell 在当前目录下会有的环境运行，不安装任何东西。适用于没有 shell 钩子的场合：\
             IDE 任务、CI 步骤、计划任务。\n\n示例：\n  osdk exec --tool node@22 -- node -v\n  \
             osdk exec -- cargo build",
        ),
    );
    m.insert(
        "help.exec.flag.tool",
        (
            "Tool request to expose, repeatable (e.g. --tool node@20); omit to use this directory's own selection",
            "要暴露的工具请求，可重复（如 --tool node@20）；省略则使用当前目录自己的选择",
        ),
    );
    m.insert(
        "help.env.about",
        (
            "Print the environment an activated shell would have here",
            "打印激活的 shell 在此目录下会有的环境",
        ),
    );
    m.insert(
        "help.env.long",
        (
            "Print the environment an activated shell would have in this directory, for \
             IDEs, CI, containers and scripts that run without a shell hook.\n\ndotenv and json \
             spell out the complete PATH; the shell formats prepend to the existing one and \
             are meant to be evaluated once, in a shell that is not activated.\n\nEXAMPLES:\n  \
             osdk env > .env\n  osdk env --format json\n  eval \"$(osdk env --format bash)\"",
            "打印激活的 shell 在当前目录下会有的环境，供没有 shell 钩子的 IDE、CI、容器和脚本\
             使用。\n\ndotenv 和 json 写出完整的 PATH；shell 格式在现有 PATH 前追加，用于在未\
             激活的 shell 里执行一次。\n\n示例：\n  osdk env > .env\n  osdk env --format json\n  \
             eval \"$(osdk env --format bash)\"",
        ),
    );
    m.insert(
        "help.env.flag.format",
        (
            "Output format: dotenv|json|bash|zsh|fish|powershell",
            "输出格式：dotenv|json|bash|zsh|fish|powershell",
        ),
    );
    m.insert(
        "help.completions.about",
        ("Generate shell completion code", "生成 Shell 补全脚本"),
    );
    m.insert(
        "help.deactivate.about",
        (
            "Remove shell integration and restore the original environment",
            "移除 Shell 集成并恢复原始环境",
        ),
    );
    m.insert(
        "help.alias.about",
        (
            "Manage user-defined version aliases",
            "管理用户自定义版本别名",
        ),
    );
    m.insert(
        "help.flag.lang",
        (
            "Output language (en|zh); overrides locale and OSDK_LANG",
            "输出语言（en|zh）；覆盖 locale 与 OSDK_LANG",
        ),
    );

    // ---- per-command help: about + long + examples -----------------------
    m.insert(
        "help.install.about",
        ("Install one or more tools", "安装一个或多个工具"),
    );
    m.insert(
        "help.install.long",
        (
            "Install one or more tools. With no arguments, installs the versions pinned by the \
             resolved config (osdk.toml / .tool-versions) for this directory.\n\nEXAMPLES:\n  \
             osdk install node@20\n  osdk install go@1.22 python@3.12\n  osdk install rust@stable \
             -o profile=minimal -o components=clippy,rustfmt\n  osdk install github:sharkdp/fd",
            "安装一个或多个工具。若不带参数，则安装当前目录解析配置（osdk.toml / .tool-versions）\
             中固定的版本。\n\n示例：\n  osdk install node@20\n  osdk install go@1.22 python@3.12\n  \
             osdk install rust@stable -o profile=minimal -o components=clippy,rustfmt\n  \
             osdk install github:sharkdp/fd",
        ),
    );
    m.insert(
        "help.install.arg.tools",
        (
            "Tools to install, e.g. `node@20`, `go@1.22`, `github:cli/cli@2.62.0`",
            "要安装的工具，例如 `node@20`、`go@1.22`、`github:cli/cli@2.62.0`",
        ),
    );
    m.insert(
        "help.install.flag.include_lazy",
        (
            "Include configured tools marked `lazy = true` in a no-argument install",
            "无参数安装时也包含标记为 `lazy = true` 的工具",
        ),
    );
    m.insert(
        "help.opt",
        (
            "Backend-specific option as key=value (repeatable), e.g. `-o profile=minimal` (rust), \
             `-o distribution=zulu` (java)",
            "后端特定选项，形如 key=value（可重复），例如 `-o profile=minimal`（rust）、\
             `-o distribution=zulu`（java）",
        ),
    );
    m.insert(
        "help.list.about",
        ("List installed versions", "列出已安装的版本"),
    );
    m.insert(
        "help.list.arg.tool",
        ("Restrict to a single tool", "仅限单个工具"),
    );
    m.insert(
        "help.list_remote.about",
        (
            "List installable versions from the remote index",
            "从远程索引列出可安装的版本",
        ),
    );
    m.insert(
        "help.list_remote.arg.tool",
        (
            "Tool to query, e.g. `node` or `github:sharkdp/fd`",
            "要查询的工具，例如 `node` 或 `github:sharkdp/fd`",
        ),
    );
    m.insert(
        "help.list_remote.arg.filter",
        (
            "Only show versions matching this prefix (e.g. `20`)",
            "仅显示匹配该前缀的版本（例如 `20`）",
        ),
    );
    m.insert(
        "help.use.about",
        (
            "Install (if needed) and set the active version",
            "安装（如有需要）并设置生效版本",
        ),
    );
    m.insert(
        "help.use.long",
        (
            "Install a tool if needed and make it active. For ordinary SDKs, the default writes a \
             project pin; --global writes the user default. For `npm:<package>` inside a Node \
             project, the default modifies package.json and its native lockfile, then records the npm \
             selection in project osdk.toml and exact Node/npm metadata in osdk.lock. `--global` ignores the current \
             project, installs into an osdk-managed prefix, and updates the user config and lock. \
             Installer auto-selection follows a declared packageManager, then an incumbent \
             lockfile, and otherwise defaults to npm; npm \
             package build scripts are disabled by default. A `go:<module-or-command-path>` tool \
             uses one exact managed Go runtime and records its selected proxy/module root in \
             osdk.lock.\n\nEXAMPLES:\n  osdk use node@20\n  osdk use npm:prettier@3 -o \
             installer=auto\n  osdk use go@1.24\n  osdk use \
             go:golang.org/x/tools/gopls@0.20.0\n  osdk use -g npm:prettier@3 -o allow_builds=false",
            "如有需要则安装工具并使其生效。对于普通 SDK，默认写入项目版本固定；--global 写入用户默认值。\
             对 Node 项目中的 `npm:<package>`，默认会修改 package.json 及其原生锁文件，然后在项目 \
             osdk.toml 中记录 npm 选择，并在 osdk.lock 中记录精确的 Node/npm 元数据。`--global` 会忽略当前项目，安装到 \
             osdk 管理的隔离前缀，并更新用户配置和锁文件。安装器自动选择优先遵循已声明的 packageManager，\
             其次沿用现有锁文件的归属者，否则默认使用 npm；npm 包构建脚本默认禁用。\
             `go:<module-or-command-path>` 工具使用一个精确受管 \
             Go runtime，并在 osdk.lock 中记录所选 proxy/module root。\n\n示例：\n  osdk use \
             node@20\n  osdk use npm:prettier@3 -o installer=auto\n  osdk use go@1.24\n  osdk use \
             go:golang.org/x/tools/gopls@0.20.0\n  osdk use -g npm:prettier@3 -o allow_builds=false",
        ),
    );
    m.insert(
        "help.use.arg.tool",
        (
            "Tool and version, e.g. `node@20`, `npm:prettier@3`, or `go:golang.org/x/tools/gopls@0.20.0`",
            "工具与版本，例如 `node@20`、`npm:prettier@3` 或 `go:golang.org/x/tools/gopls@0.20.0`",
        ),
    );
    m.insert(
        "help.use.flag.global",
        (
            "Use global selection; npm packages use a controlled prefix, while Go tools use the user configuration and lock",
            "使用全局选择；npm 包使用受控前缀，Go 工具使用用户配置与用户锁文件",
        ),
    );
    m.insert(
        "help.use.flag.opt",
        (
            "Backend option as key=value (repeatable); npm packages support `installer=auto|npm|pnpm` (auto defaults to npm) and `allow_builds=false|true|package,...` for non-project installs (npm accepts booleans only; project installs always disable scripts); Go tools support `tags` and allowlisted `env`",
            "后端选项，形如 key=value（可重复）；npm 包支持 `installer=auto|npm|pnpm`（auto 默认使用 npm），非项目安装支持 `allow_builds=false|true|包名,...`（npm 仅接受布尔值；项目安装始终禁用脚本）；Go 工具支持 `tags` 与白名单 `env`",
        ),
    );
    m.insert(
        "help.uninstall.about",
        ("Uninstall a tool version", "卸载某个工具版本"),
    );
    m.insert(
        "help.uninstall.arg.tool",
        (
            "Tool and version, e.g. `node@20.11.1`",
            "工具与版本，例如 `node@20.11.1`",
        ),
    );
    m.insert(
        "help.uninstall.flag.global",
        (
            "Remove a user-global npm package installation, configuration, lock entry, and shims; other backends are not supported",
            "删除用户级全局 npm 包安装及其配置、锁条目和 shim；其他 backend 尚不支持",
        ),
    );
    m.insert(
        "help.current.sources",
        (
            "Inspect applicable sources, effective order and discovery evidence",
            "检查适用来源、有效排序与发现证据",
        ),
    );
    m.insert(
        "help.current.json",
        (
            "Emit one diagnostic JSON object (requires --sources)",
            "输出单个诊断 JSON 对象（需要 --sources）",
        ),
    );
    m.insert(
        "help.current.project",
        (
            "Inspect this project directory (requires --sources)",
            "检查指定项目目录（需要 --sources）",
        ),
    );
    m.insert(
        "help.current.probe",
        (
            "Run bounded native version probes; never install missing runtimes",
            "运行有时限的原生版本探测；不安装缺失的运行时",
        ),
    );
    m.insert(
        "help.current.about",
        (
            "Show the active version of each tool for the current directory",
            "显示当前目录下每个工具的生效版本",
        ),
    );
    m.insert(
        "help.where.about",
        (
            "Print the install directory of a tool version",
            "打印某个工具版本的安装目录",
        ),
    );
    m.insert(
        "help.where.flag.global",
        (
            "Resolve an npm package from global scope, ignoring project selection; other backends are not supported",
            "从全局作用域定位 npm 包并忽略项目选择；其他 backend 尚不支持",
        ),
    );
    m.insert(
        "help.which.about",
        (
            "Print the executable selected for a command",
            "打印当前选中的命令可执行文件",
        ),
    );
    m.insert(
        "help.which.arg.command",
        (
            "Command name, e.g. node or prettier",
            "命令名，例如 node 或 prettier",
        ),
    );
    m.insert(
        "help.which.flag.json",
        (
            "Emit machine-readable resolution and runtime information",
            "输出机器可读的解析与运行时信息",
        ),
    );
    m.insert(
        "help.reshim.about",
        ("Regenerate shim launchers", "重新生成 shim 启动器"),
    );
    m.insert(
        "help.activate.about",
        (
            "Print shell integration to eval",
            "打印用于 eval 的 shell 集成脚本",
        ),
    );
    m.insert(
        "help.activate.long",
        (
            "Print a shell snippet that activates osdk for the current shell. Add it to your \
             shell rc file.\n\nEXAMPLES:\n  eval \"$(osdk activate bash)\"   # ~/.bashrc\n  osdk \
             activate zsh >> ~/.zshrc\n  osdk activate fish | source",
            "打印一段用于当前 shell 的激活脚本，将其加入你的 shell 配置文件。\n\n示例：\n  eval \
             \"$(osdk activate bash)\"   # ~/.bashrc\n  osdk activate zsh >> ~/.zshrc\n  osdk \
             activate fish | source",
        ),
    );
    m.insert(
        "help.activate.arg.shell",
        (
            "Target shell: bash|zsh|fish|powershell",
            "目标 shell：bash|zsh|fish|powershell",
        ),
    );
    m.insert(
        "help.source.about",
        ("Manage download sources (mirrors)", "管理下载源（镜像）"),
    );
    m.insert(
        "help.source.long",
        (
            "Manage SDK and model-provider download sources. osdk auto-selects fast endpoints with \
             failover; model probes use a real target repository and bounded file download.\n\nEXAMPLES:\n  \
             osdk source list node\n  osdk source test node\n  osdk source test modelscope --model \
             Qwen/Qwen2.5-0.5B-Instruct@master\n  osdk source pin modelscope modelscope-cn",
            "管理 SDK 与模型 Provider 下载源。osdk 自动选择快速 endpoint 并支持故障转移；模型探测会使用\
             真实目标仓库与有界文件下载。\n\n示例：\n  osdk source list node\n  osdk source test node\n  \
             osdk source test modelscope --model Qwen/Qwen2.5-0.5B-Instruct@master\n  \
             osdk source pin modelscope modelscope-cn",
        ),
    );
    m.insert(
        "help.registry.about",
        (
            "Inspect project dependency registry selection",
            "查看项目依赖 Registry 的选择",
        ),
    );
    m.insert(
        "help.config.about",
        ("Inspect or edit configuration", "查看或编辑配置"),
    );
    m.insert(
        "help.config.migrate.about",
        (
            "Rewrite legacy section names to the canonical configuration layout",
            "将旧配置段名迁移到规范布局",
        ),
    );
    m.insert(
        "help.config.migrate.flag.dry_run",
        (
            "Show section moves without writing",
            "只显示迁移计划，不写文件",
        ),
    );
    m.insert(
        "help.config.migrate.flag.global",
        (
            "Migrate the user configuration instead of the current project",
            "迁移用户配置，而不是当前项目配置",
        ),
    );
    m.insert(
        "help.trust.about",
        (
            "Trust a project's execution-affecting configuration",
            "信任会影响执行行为的项目配置",
        ),
    );
    m.insert(
        "help.trust.arg.path",
        (
            "Project config file or directory (default: nearest config)",
            "项目配置文件或目录（默认：最近的配置）",
        ),
    );
    m.insert(
        "help.trust.list.about",
        (
            "List content-bound trusted project configurations",
            "列出绑定配置内容的受信任项目配置",
        ),
    );
    m.insert(
        "help.untrust.about",
        (
            "Remove trust for a project configuration",
            "取消对项目配置的信任",
        ),
    );
    m.insert(
        "help.node.about",
        ("Manage Node-specific workflows", "管理 Node 专属工作流"),
    );
    m.insert(
        "help.node.migrate.about",
        (
            "Plan or apply global npm package migration",
            "规划或执行全局 npm 包迁移",
        ),
    );
    m.insert(
        "help.node.migrate.arg.from",
        ("Source managed Node version", "来源受管 Node 版本"),
    );
    m.insert(
        "help.node.migrate.arg.to",
        ("Target managed Node version", "目标受管 Node 版本"),
    );
    m.insert(
        "help.node.migrate.flag.apply",
        (
            "Apply the migration instead of printing a plan",
            "执行迁移，而不是只打印计划",
        ),
    );
    m.insert(
        "help.python.about",
        ("Manage Python-specific workflows", "管理 Python 专属工作流"),
    );
    m.insert(
        "help.model.about",
        (
            "Manage immutable local large-model snapshots",
            "管理不可变的本地大模型快照",
        ),
    );
    m.insert(
        "help.model.use.about",
        (
            "Declare a project model without downloading it",
            "声明项目模型但不立即下载",
        ),
    );
    m.insert(
        "help.model.use.arg.name",
        ("Local logical model name", "本地逻辑模型名称"),
    );
    m.insert(
        "help.model.use.arg.reference",
        (
            "Provider reference such as hf:Qwen/Qwen2.5-7B-Instruct@main",
            "模型源引用，例如 hf:Qwen/Qwen2.5-7B-Instruct@main",
        ),
    );
    m.insert(
        "help.model.use.flag.endpoint",
        ("Override the provider endpoint", "覆盖模型源 endpoint"),
    );
    m.insert(
        "help.model.use.flag.include",
        (
            "Include files matching a glob (repeatable)",
            "包含匹配 glob 的文件（可重复）",
        ),
    );
    m.insert(
        "help.model.use.flag.exclude",
        (
            "Exclude files matching a glob (repeatable)",
            "排除匹配 glob 的文件（可重复）",
        ),
    );
    m.insert(
        "help.model.use.flag.variant",
        (
            "Optional format or quantization label",
            "可选的格式或量化变体标签",
        ),
    );
    m.insert(
        "help.model.use.flag.kind",
        ("Semantic role of the model bytes", "模型文件的语义类型"),
    );
    m.insert(
        "help.model.use.flag.family",
        ("Architecture or ecosystem family", "模型架构或生态家族"),
    );
    m.insert(
        "help.model.use.flag.derived_from",
        ("Upstream or base-model lineage", "上游或基础模型血缘"),
    );
    m.insert(
        "help.model.use.flag.view",
        (
            "Declare a consumer view for this model",
            "为此模型声明消费者视图",
        ),
    );
    m.insert(
        "help.model.use.flag.profile",
        ("View profile name", "视图配置名称"),
    );
    m.insert(
        "help.model.use.flag.map",
        (
            "Map a repository prefix to a consumer category",
            "将仓库路径前缀映射到消费者类别",
        ),
    );
    m.insert(
        "help.model.use.flag.sync",
        ("Materialize this model immediately", "立即物化此模型"),
    );
    m.insert(
        "help.model.import.about",
        (
            "Import local model bytes into an immutable snapshot",
            "将本地模型文件导入不可变快照",
        ),
    );
    m.insert(
        "help.model.import.arg.name",
        ("Local logical model name", "本地逻辑模型名称"),
    );
    m.insert(
        "help.model.import.arg.path",
        ("Existing local file or directory", "现有本地文件或目录"),
    );
    m.insert(
        "help.model.import.flag.target_path",
        (
            "Snapshot-relative destination for a single file",
            "单文件在快照内的相对目标路径",
        ),
    );
    m.insert(
        "help.model.import.flag.view",
        (
            "Render a consumer view after import",
            "导入后渲染消费者视图",
        ),
    );
    m.insert(
        "help.model.unuse.about",
        (
            "Remove a project model declaration and managed state",
            "移除项目模型声明及受管状态",
        ),
    );
    m.insert(
        "help.model.unuse.arg.name",
        ("Local logical model name", "本地逻辑模型名称"),
    );
    m.insert(
        "help.model.unuse.flag.keep_snapshot",
        ("Keep the local snapshot bytes", "保留本地模型快照"),
    );
    m.insert(
        "help.model.sync.about",
        (
            "Materialize declared models and replay the lock",
            "物化已声明模型并复现锁文件",
        ),
    );
    m.insert(
        "help.model.sync.arg.name",
        ("Optional logical model name", "可选的逻辑模型名称"),
    );
    m.insert(
        "help.model.sync.flag.prune",
        (
            "Remove local snapshots not declared by the lock",
            "删除锁文件未声明的本地快照",
        ),
    );
    m.insert(
        "help.model.sync.flag.dry_run",
        ("Report changes without applying them", "仅报告变更而不执行"),
    );
    m.insert(
        "help.model.list.about",
        ("List local model snapshots", "列出本地模型快照"),
    );
    m.insert(
        "help.model.show.about",
        ("Show one local model snapshot", "显示一个本地模型快照"),
    );
    m.insert(
        "help.model.flag.json",
        (
            "Emit deterministic, schema-versioned JSON",
            "输出确定且带 schema 版本的 JSON",
        ),
    );
    m.insert(
        "help.model.flag.jsonl",
        (
            "Emit one schema-versioned JSON event per line",
            "每行输出一个带 schema 版本的 JSON 事件",
        ),
    );
    m.insert(
        "help.model.path.about",
        ("Print a model snapshot path", "打印模型快照路径"),
    );
    m.insert(
        "help.model.verify.about",
        (
            "Verify every file in a model snapshot",
            "验证模型快照中的每个文件",
        ),
    );
    m.insert(
        "help.model.remove.about",
        (
            "Remove local snapshots for a model",
            "移除某个模型的本地快照",
        ),
    );
    m.insert(
        "help.model.env.about",
        (
            "Manage provider environment exported by shell activation",
            "管理由 shell activation 导出的模型 Provider 环境",
        ),
    );
    m.insert(
        "help.model.env.enable.about",
        (
            "Persistently export provider endpoint and cache variables",
            "持久导出模型 Provider endpoint 与缓存变量",
        ),
    );
    m.insert(
        "help.model.env.enable.arg.provider",
        (
            "Provider to enable; omit to enable both",
            "要启用的 Provider；省略则同时启用两个",
        ),
    );
    m.insert(
        "help.model.env.enable.flag.force",
        (
            "Override provider variables already set by the user",
            "覆盖用户已设置的模型 Provider 变量",
        ),
    );
    m.insert(
        "help.model.env.disable.about",
        (
            "Stop exporting provider variables and restore original values",
            "停止导出模型 Provider 变量并恢复原值",
        ),
    );
    m.insert(
        "help.model.env.list.about",
        (
            "Show persisted adapter state and effective exports",
            "显示持久 adapter 状态与生效导出变量",
        ),
    );
    m.insert(
        "help.python.find.about",
        (
            "Find managed, PATH, and system Python interpreters",
            "发现受管、PATH 和系统 Python 解释器",
        ),
    );
    m.insert(
        "help.python.find.arg.request",
        (
            "Optional request such as pypy-3.11 or 3.14+freethreaded",
            "可选请求，例如 pypy-3.11 或 3.14+freethreaded",
        ),
    );
    m.insert(
        "help.rust.about",
        (
            "Manage isolated Rust components, targets, overrides, and linked toolchains",
            "管理隔离的 Rust 组件、目标、override 和链接工具链",
        ),
    );
    m.insert(
        "help.cache.about",
        (
            "Manage the shared caches (store + downstream)",
            "管理共享缓存（存储区 + 下游）",
        ),
    );
    m.insert(
        "help.container.about",
        (
            "Inspect and operate native container runtimes, builders, and caches",
            "检查并操作原生容器运行时、构建器和缓存",
        ),
    );
    m.insert(
        "help.container.pull.about",
        (
            "Pull an image once through a selected native runtime",
            "通过选中的原生运行时拉取一次镜像",
        ),
    );
    m.insert(
        "help.container.pull.arg.image",
        ("OCI image reference to pull", "要拉取的 OCI 镜像引用"),
    );
    m.insert(
        "help.container.pull.flag.runtime",
        (
            "Runtime selector: auto|docker|containerd (default: effective config)",
            "运行时选择：auto|docker|containerd（默认：生效配置）",
        ),
    );
    m.insert(
        "help.container.pull.flag.platform",
        (
            "OCI platform OS/ARCH[/VARIANT] (default: effective config)",
            "OCI 平台 OS/ARCH[/VARIANT]（默认：生效配置）",
        ),
    );
    m.insert(
        "help.container.pull.flag.address",
        (
            "Explicit containerd daemon address; requires --namespace",
            "显式 containerd 守护进程地址；要求同时提供 --namespace",
        ),
    );
    m.insert(
        "help.container.pull.flag.namespace",
        (
            "Explicit containerd namespace; requires --address",
            "显式 containerd namespace；要求同时提供 --address",
        ),
    );
    m.insert(
        "help.container.prune.about",
        (
            "Preview or execute one narrowly scoped native prune",
            "预览或执行一个窄范围原生清理",
        ),
    );
    m.insert(
        "help.container.prune.flag.runtime",
        (
            "Required owner: docker|buildkit|containerd",
            "必选所有者：docker|buildkit|containerd",
        ),
    );
    m.insert(
        "help.container.prune.flag.scope",
        (
            "Required narrow scope: images|build-cache",
            "必选窄范围：images|build-cache",
        ),
    );
    m.insert(
        "help.container.prune.flag.context",
        (
            "Docker context to discover and bind into the preview",
            "要发现并绑定到预览的 Docker context",
        ),
    );
    m.insert(
        "help.container.prune.flag.builder",
        (
            "Buildx builder to discover and bind into the preview",
            "要发现并绑定到预览的 Buildx 构建器",
        ),
    );
    m.insert(
        "help.container.prune.flag.execute",
        (
            "Execute after displaying and confirming the preview",
            "显示并确认预览后执行",
        ),
    );
    m.insert(
        "help.container.prune.flag.accept_preview",
        (
            "Exact sha256 preview id accepted for this execution",
            "本次执行接受的精确 sha256 预览 ID",
        ),
    );
    m.insert(
        "help.container.doctor.about",
        (
            "Diagnose the selected native runtime and Buildx builder",
            "诊断选中的原生运行时和 Buildx 构建器",
        ),
    );
    m.insert(
        "help.container.cache.about",
        ("Inspect native container caches", "检查原生容器缓存"),
    );
    m.insert(
        "help.container.cache.status.about",
        (
            "Report aggregate native cache usage without scanning private stores",
            "报告原生缓存汇总用量，不扫描私有存储目录",
        ),
    );
    m.insert(
        "help.container.registry.about",
        (
            "Test OCI registries and configured or built-in mirrors",
            "测试 OCI Registry 和已配置或内置镜像",
        ),
    );
    m.insert(
        "help.container.registry.test.about",
        (
            "Run a bounded anonymous OCI registry diagnostic",
            "执行有界的匿名 OCI Registry 诊断",
        ),
    );
    m.insert(
        "help.container.registry.arg.registry",
        (
            "Upstream registry host with an optional port",
            "上游 Registry 主机名，可带端口",
        ),
    );
    m.insert(
        "help.container.registry.test.flag.image",
        (
            "Optional OCI image for manifest and bounded blob checks",
            "用于 Manifest 和有界 Blob 检查的可选 OCI 镜像",
        ),
    );
    m.insert(
        "help.container.registry.test.flag.platform",
        (
            "OCI platform OS/ARCH[/VARIANT] (default: explicit effective config)",
            "OCI 平台 OS/ARCH[/VARIANT]（默认：生效配置中的显式平台）",
        ),
    );
    m.insert(
        "help.container.registry.test.flag.json",
        (
            "Emit schema-versioned JSON; live timing fields vary between runs",
            "输出带 schema 版本的 JSON；实时耗时字段会随运行变化",
        ),
    );
    m.insert(
        "help.container.mirrors.about",
        (
            "Benchmark, plan, and apply native registry mirror changes",
            "测速、规划并应用原生 Registry 镜像变更",
        ),
    );
    m.insert(
        "help.container.mirrors.plan.about",
        (
            "Plan one registry's native mirror changes without writing",
            "规划单个 Registry 的原生镜像变更，但不写入",
        ),
    );
    m.insert(
        "help.container.mirrors.plan.flag.runtime",
        (
            "Required native control plane: docker|containerd|buildkit",
            "必选原生控制面：docker|containerd|buildkit",
        ),
    );
    m.insert(
        "help.container.mirrors.plan.flag.native_config",
        (
            "Explicit Docker daemon JSON, containerd hosts.toml, or BuildKit TOML path",
            "显式 Docker daemon JSON、containerd hosts.toml 或 BuildKit TOML 路径",
        ),
    );
    m.insert(
        "help.container.mirrors.plan.flag.containerd_main_config",
        (
            "Explicit main containerd TOML path when config_path is absent",
            "config_path 缺失时显式指定 containerd 主 TOML 路径",
        ),
    );
    m.insert(
        "help.container.mirrors.apply.about",
        (
            "Benchmark, confirm, and atomically apply one ready mirror plan",
            "测速、确认并原子应用一个 ready 镜像计划",
        ),
    );
    m.insert(
        "help.container.mirrors.apply.flag.native_config",
        (
            "Exact native config file to fingerprint and atomically replace",
            "要进行指纹校验并原子替换的精确原生配置文件",
        ),
    );
    m.insert(
        "help.container.mirrors.apply.flag.image",
        (
            "Benchmark image (default for Docker Hub: library/alpine:latest)",
            "测速镜像（Docker Hub 默认：library/alpine:latest）",
        ),
    );
    m.insert(
        "help.container.mirrors.apply.flag.accept_plan",
        (
            "Generated plan id required for unattended --yes application",
            "无人值守 --yes 应用所需的本次计划 ID",
        ),
    );
    m.insert(
        "help.container.mirrors.apply.flag.dry_run",
        (
            "Benchmark and print the generated plan without writing",
            "仅测速并输出生成的计划，不写入配置",
        ),
    );
    m.insert(
        "help.container.mirrors.apply.flag.json",
        (
            "Emit schema-versioned JSON; live benchmark timing fields vary",
            "输出带 schema 版本的 JSON；实时测速耗时会变化",
        ),
    );
    m.insert(
        "help.container.doctor.flag.runtime",
        (
            "Runtime selector: auto|docker|containerd (default: effective config)",
            "运行时选择：auto|docker|containerd（默认：生效配置）",
        ),
    );
    m.insert(
        "help.container.cache.status.flag.runtime",
        (
            "Cache owner: auto|docker|containerd|buildkit (default: effective config)",
            "缓存所有者：auto|docker|containerd|buildkit（默认：生效配置）",
        ),
    );
    m.insert(
        "help.container.flag.builder",
        (
            "Buildx builder name (default: effective config)",
            "Buildx 构建器名称（默认：生效配置）",
        ),
    );
    m.insert(
        "help.container.flag.json",
        (
            "Emit deterministic, schema-versioned JSON",
            "输出确定且带 schema 版本的 JSON",
        ),
    );
    m.insert(
        "help.container.flag.check",
        (
            "Emit the report, then exit nonzero unless the result is healthy",
            "先输出报告；结果不健康时再以非零状态退出",
        ),
    );
    m.insert(
        "help.prune.about",
        (
            "Garbage-collect unreferenced store objects",
            "回收未被引用的存储区对象",
        ),
    );
    m.insert(
        "help.prune.flag.dry_run",
        (
            "Preview object hashes, total count and logical bytes without deleting",
            "预览对象哈希、总数和逻辑字节数，不删除文件",
        ),
    );
    m.insert(
        "help.doctor.about",
        (
            "Diagnostics: dirs, mirrors, same-fs, link mode",
            "诊断：目录、镜像、同文件系统、链接模式",
        ),
    );
    m.insert(
        "help.self.about",
        (
            "Manage the osdk installation itself",
            "管理 osdk 自身的安装",
        ),
    );
    m.insert(
        "help.self.upgrade.about",
        (
            "Download the latest release and replace this osdk installation",
            "下载最新发行版并替换当前的 osdk 安装",
        ),
    );
    m.insert(
        "help.self.upgrade.long",
        (
            "Download the latest osdk release and replace this installation.\n\n\
             Both `osdk` and `osdk-shim` are replaced together, from the release \
             asset built for this platform; a failure part-way restores the \
             previous pair. Download sources are speed-probed exactly as tool \
             downloads are, so a configured or built-in GitHub mirror is used \
             when it is the faster route. Inspect that choice with \
             `osdk source list self` and `osdk source test self`, and override \
             it with `osdk source pin self <id>` or `--source <id>`.",
            "下载最新的 osdk 发行版并替换当前安装。\n\n\
             `osdk` 与 `osdk-shim` 会一起替换，使用为当前平台构建的发行包；中途失败会\
             恢复原来的两个程序。下载源与工具下载一样会做测速，因此当配置的或内置的 \
             GitHub 镜像更快时会走镜像。可用 `osdk source list self` 和 \
             `osdk source test self` 查看选择结果，并用 `osdk source pin self <id>` \
             或 `--source <id>` 覆盖。",
        ),
    );
    m.insert(
        "help.self.upgrade.flag.version",
        (
            "Install this release instead of the latest one, e.g. 0.0.5",
            "安装指定发行版而非最新版，例如 0.0.5",
        ),
    );
    m.insert(
        "help.self.upgrade.flag.dry_run",
        (
            "Report the available version without downloading or replacing it",
            "只报告可用版本，不下载也不替换",
        ),
    );
    m.insert(
        "help.self.upgrade.flag.force",
        (
            "Reinstall even when the running version is already the target",
            "即使当前版本已是目标版本也重新安装",
        ),
    );

    // source subcommands
    m.insert(
        "help.source.list.about",
        ("List sources for a tool", "列出某个工具的源"),
    );
    m.insert(
        "help.source.test.about",
        (
            "Probe sources and print the speed ranking; model providers require --model",
            "探测源并打印测速排名；模型源需要 --model",
        ),
    );
    m.insert(
        "help.source.test.flag.model",
        (
            "Target model repository for huggingface/modelscope probes",
            "huggingface/modelscope 探测使用的目标模型仓库",
        ),
    );
    m.insert(
        "help.source.add.about",
        ("Add a custom source", "添加自定义源"),
    );
    m.insert(
        "help.source.add.flag.forward_credentials",
        (
            "Allow this custom endpoint to receive provider credentials",
            "允许该自定义 endpoint 接收模型源凭据",
        ),
    );
    m.insert(
        "help.source.remove.about",
        ("Remove a custom source", "移除自定义源"),
    );
    m.insert(
        "help.source.pin.about",
        ("Pin a tool to a source id", "将工具固定到某个源 id"),
    );
    m.insert(
        "help.source.unpin.about",
        ("Remove a tool's source pin", "取消某个工具的源固定"),
    );

    // dependency-registry subcommands
    m.insert(
        "help.registry.test.about",
        (
            "Probe dependency registries and show the selection plan",
            "探测项目依赖 Registry 并显示选择方案",
        ),
    );
    m.insert(
        "help.registry.test.arg.manager",
        (
            "Package manager to test; omit to test all supported managers",
            "要测试的包管理器；省略则测试所有支持的包管理器",
        ),
    );

    // config subcommands
    m.insert(
        "help.config.path.about",
        ("Print config file paths", "打印配置文件路径"),
    );
    m.insert(
        "help.config.list.about",
        ("Print resolved settings", "打印解析后的设置"),
    );

    // cache subcommands
    m.insert(
        "help.cache.dir.about",
        ("Print shared cache directories", "打印共享缓存目录"),
    );
    m.insert(
        "help.cache.env.about",
        (
            "Print downstream package-cache redirections",
            "打印下游包缓存的重定向",
        ),
    );
    m.insert(
        "help.cache.clean.about",
        (
            "Remove downloaded archives and the uv/pip caches (keep store + installs)",
            "删除下载归档与 uv/pip 缓存（保留存储区与已安装内容）",
        ),
    );

    m
}

#[cfg(test)]
mod tests {
    use super::*;

    const NPM_SCOPE_AND_SCHEMA3_KEYS: &[&str] = &[
        "err.npm_installer_invalid",
        "err.npm_scope_invalid",
        "err.npm_installer_option_type",
        "err.npm_project_file_not_regular",
        "err.npm_manager_lock_owner_conflict",
        "err.npm_declared_installer_unsupported",
        "err.npm_installer_lock_conflict",
        "err.npm_project_lock_ambiguous",
        "err.npm_native_lock_parse",
        "err.npm_native_lock_version_numeric_required",
        "err.npm_native_lock_version_missing",
        "err.npm_native_lock_version_malformed",
        "err.npm_graph_lock_version_unsupported",
        "err.npm_default_installer_invalid",
        "err.npm_managed_npm_missing",
        "err.npm_native_install_failed",
        "err.npm_native_install_timeout",
        "err.npm_native_install_spawn_failed",
        "err.package_manager_manifest_read",
        "err.package_manager_manifest_parse",
        "err.package_manager_field_type",
        "err.package_manager_dev_engines_empty",
        "err.package_manager_name_missing",
        "err.package_manager_version_missing",
        "err.package_manager_declaration_invalid",
        "err.package_manager_unsupported",
        "err.package_manager_name_invalid",
        "err.package_manager_version_not_exact",
        "err.lock_npm_installer_unsupported",
        "err.lock_schema3_npm_artifact_forbidden",
        "err.lock_schema3_npm_private_option_forbidden",
        "err.lock_schema3_npm_metadata_missing",
        "err.lock_schema3_npm_legacy_metadata",
        "err.lock_schema2_npm_schema3_metadata",
        "err.lock_npm_native_format_unsupported",
        "err.lock_npm_node_version_not_exact",
        "err.lock_npm_native_metadata_missing",
        "help.use.long",
        "help.use.arg.tool",
        "help.use.flag.global",
        "help.use.flag.opt",
        "help.uninstall.flag.global",
        "help.where.flag.global",
    ];

    #[test]
    fn npm_scope_and_schema3_messages_are_bilingual_with_matching_placeholders() {
        let catalog = build();
        for key in NPM_SCOPE_AND_SCHEMA3_KEYS {
            let &(english, chinese) = catalog.get(key).unwrap_or_else(|| panic!("missing {key}"));
            assert!(!english.is_empty(), "missing English for {key}");
            assert!(!chinese.is_empty(), "missing Chinese for {key}");
            assert_ne!(english, chinese, "Chinese is not translated for {key}");
            assert_eq!(
                placeholders(english),
                placeholders(chinese),
                "placeholder mismatch for {key}"
            );
        }
    }

    #[test]
    fn npm_scope_errors_and_use_help_have_chinese_regressions() {
        let catalog = build();
        let conflict = crate::i18n::interpolate(
            catalog["err.npm_manager_lock_owner_conflict"].1,
            &[
                ("manifest", "/repo/package.json"),
                ("manager", "npm"),
                ("lock", "/repo/pnpm-lock.yaml"),
                ("owner", "pnpm"),
            ],
        );
        assert!(conflict.contains("声明的包管理器"));
        assert!(conflict.contains("/repo/package.json"));
        assert!(conflict.contains("/repo/pnpm-lock.yaml"));

        let schema = crate::i18n::interpolate(
            catalog["err.lock_schema3_npm_metadata_missing"].1,
            &[("backend", "npm:prettier"), ("platform", "linux-x64")],
        );
        assert!(schema.contains("缺少 npm 元数据"));
        assert!(schema.contains("npm:prettier"));

        let help = catalog["help.use.long"].1;
        for expected in [
            "package.json",
            "原生锁文件",
            "osdk.toml",
            "osdk.lock",
            "--global",
            "忽略当前项目",
            "隔离前缀",
            "packageManager",
            "构建脚本默认禁用",
        ] {
            assert!(
                help.contains(expected),
                "Chinese use help misses {expected}"
            );
        }
        let option = catalog["help.use.flag.opt"].1;
        for expected in [
            "installer=auto|npm|pnpm",
            "allow_builds",
            "项目安装始终禁用脚本",
        ] {
            assert!(
                option.contains(expected),
                "Chinese -o help misses {expected}"
            );
        }
    }

    #[test]
    fn container_cli_messages_are_bilingual_with_matching_placeholders() {
        let catalog = build();
        for key in [
            "help.container.about",
            "help.container.pull.about",
            "help.container.pull.arg.image",
            "help.container.pull.flag.runtime",
            "help.container.pull.flag.platform",
            "help.container.pull.flag.address",
            "help.container.pull.flag.namespace",
            "help.container.prune.about",
            "help.container.prune.flag.runtime",
            "help.container.prune.flag.scope",
            "help.container.prune.flag.context",
            "help.container.prune.flag.builder",
            "help.container.prune.flag.execute",
            "help.container.prune.flag.accept_preview",
            "help.container.doctor.about",
            "help.container.cache.status.about",
            "help.container.registry.about",
            "help.container.registry.test.about",
            "help.container.registry.arg.registry",
            "help.container.registry.test.flag.image",
            "help.container.registry.test.flag.platform",
            "help.container.registry.test.flag.json",
            "help.container.mirrors.about",
            "help.container.mirrors.plan.about",
            "help.container.mirrors.plan.flag.runtime",
            "help.container.mirrors.plan.flag.native_config",
            "help.container.mirrors.plan.flag.containerd_main_config",
            "help.container.mirrors.apply.about",
            "help.container.mirrors.apply.flag.native_config",
            "help.container.mirrors.apply.flag.image",
            "help.container.mirrors.apply.flag.accept_plan",
            "help.container.mirrors.apply.flag.dry_run",
            "help.container.mirrors.apply.flag.json",
            "help.container.doctor.flag.runtime",
            "help.container.cache.status.flag.runtime",
            "help.container.flag.builder",
            "help.container.flag.json",
            "help.container.flag.check",
            "msg.container.doctor_conclusion",
            "msg.container.builder_status",
            "msg.container.docker_permission_heading",
            "msg.container.docker_permission_rootless",
            "msg.container.docker_permission_group",
            "msg.container.docker_permission_warning",
            "msg.container.docker_permission_other_platform",
            "msg.container.doctor.mirror",
            "msg.container.doctor.node",
            "msg.container.doctor.details_unavailable",
            "label.container.doctor.client_version",
            "label.container.doctor.server_version",
            "label.container.doctor.context_kind",
            "label.container.doctor.daemon_os",
            "label.container.doctor.daemon_architecture",
            "label.container.doctor.rootless",
            "label.container.doctor.desktop",
            "label.container.doctor.containerd_version",
            "label.container.doctor.ctr_client_version",
            "label.container.doctor.ctr_server_version",
            "label.container.doctor.config_version",
            "label.container.doctor.config_path_configured",
            "label.container.doctor.legacy_registry",
            "label.container.doctor.buildx_version",
            "label.container.doctor.driver",
            "label.container.doctor.node_version",
            "label.container.doctor.endpoint",
            "label.container.doctor.platforms",
            "label.container.yes",
            "label.container.no",
            "label.container.unknown",
            "label.container.context.local",
            "label.container.context.remote",
            "label.container.context.rootless",
            "label.container.context.desktop",
            "label.container.driver.docker",
            "label.container.driver.docker_container",
            "label.container.driver.kubernetes",
            "label.container.driver.remote",
            "label.container.driver.cloud",
            "label.container.node.running",
            "label.container.node.stopped",
            "label.container.node.inactive",
            "label.container.node.error",
            "label.container.legacy.auths",
            "label.container.legacy.configs",
            "label.container.legacy.mirrors",
            "msg.container.cache_conclusion",
            "msg.container.cache_totals",
            "msg.container.cache_record",
            "msg.container.cache_unsupported_hint",
            "msg.container.registry_conclusion",
            "msg.container.registry_api",
            "msg.container.registry_manifest",
            "msg.container.registry_mirror",
            "msg.container.registry_mirror_benchmark",
            "msg.container.mirror_plan_conclusion",
            "msg.container.mirror_plan_id",
            "msg.container.mirror_plan_summary",
            "msg.container.mirror_apply_success",
            "msg.container.mirror_apply_activation",
            "msg.container.mirror_apply_backup",
            "msg.container.prune_preview",
            "msg.container.prune_preview_id",
            "msg.container.prune_owner_scope",
            "msg.container.prune_target",
            "msg.container.prune_warning",
            "msg.container.prune_unsupported",
            "prompt.container_prune",
            "prompt.container_mirror_apply",
            "label.container.prune_owner.docker_engine",
            "label.container.prune_owner.buildkit_builder",
            "label.container.prune_owner.containerd",
            "label.container.prune_scope.dangling_images",
            "label.container.prune_scope.build_cache",
            "label.container.prune_target.docker_context",
            "label.container.prune_target.buildx_builder",
            "label.container.warning",
            "label.container.plan.ready",
            "label.container.plan.manual_only",
            "label.container.registry.authentication_required",
            "label.container.registry.access_denied",
            "label.container.registry.rate_limited",
            "label.container.registry.not_found",
            "label.container.registry.timed_out",
            "label.container.registry.protocol_error",
            "label.container.registry.corrupt",
            "label.container.registry.limit_exceeded",
            "label.container.registry_check.available",
            "label.container.registry_check.bearer_challenge",
            "label.container.registry_check.authentication_required",
            "label.container.registry_check.access_denied",
            "label.container.registry_check.rate_limited",
            "label.container.registry_check.not_found",
            "label.container.registry_check.server_error",
            "label.container.registry_check.redirect_rejected",
            "label.container.registry_check.invalid_challenge",
            "label.container.registry_check.unexpected_response",
            "label.container.registry_check.unreachable",
            "label.container.registry_check.timed_out",
            "label.container.registry_check.body_too_large",
            "label.container.registry_check.request_limit",
            "label.container.registry_check.not_tested",
            "label.container.registry_check.verified",
            "label.container.registry_check.invalid_media_type",
            "label.container.registry_check.invalid_manifest",
            "label.container.registry_check.digest_mismatch",
            "label.container.registry_check.size_mismatch",
            "label.container.registry_check.platform_not_found",
            "label.container.registry_check.not_requested",
            "label.container.registry_check.equivalent",
            "label.container.registry_check.diverged",
            "label.container.registry_check.invalid_response",
            "label.container.registry_check.supported",
            "label.container.registry_check.ignored",
            "label.container.registry_check.unsatisfiable",
            "label.container.registry_check.malformed",
            "label.container.registry_check.not_available",
            "label.container.activation.none",
            "label.container.activation.restart_daemon",
            "label.container.activation.recreate_builder",
            "label.container.plan_warning.anonymous_only_not_enforced",
            "label.container.plan_warning.docker_hub_only",
            "label.container.plan_warning.resolution_separation_unavailable",
            "label.container.plan_warning.remote_target",
            "label.container.plan_warning.managed_desktop",
            "label.container.plan_warning.native_config_path_required",
            "label.container.plan_warning.containerd_config_path_missing",
            "label.container.plan_warning.existing_native_entries_preserved",
            "label.container.plan_warning.daemon_restart_required",
            "label.container.plan_warning.builder_recreate_required",
            "label.container.plan_warning.docker_driver_uses_engine_configuration",
            "label.container.plan_warning.external_builder_configuration",
            "err.container.registry_offline",
            "err.container.registry_transport",
            "err.container.invalid_registry",
            "err.container.image_registry_mismatch",
            "err.container.invalid_platform",
            "err.container.registry_not_configured",
            "err.container.mirror_image_required",
            "err.container.no_verified_mirror",
            "err.container.docker_config_validation",
            "err.container.doctor_check_failed",
            "err.container.cache_check_failed",
            "err.container.registry_check_failed",
            "err.container.mirror_plan_not_ready",
            "err.container.accept_plan_required",
            "err.container.accept_plan_mismatch",
            "err.container.accept_plan_requires_yes",
            "err.container.mirror_plan_changed",
            "err.container.containerd_main_config_runtime",
            "err.container.containerd_main_config_already_configured",
            "err.container.builder_runtime",
            "err.container.native_config_snapshot",
            "err.container.invalid_builder",
            "err.container.pull_offline",
            "err.container.pull_unavailable",
            "err.container.invalid_containerd_target",
            "err.container.containerd_pull_selectors_required",
            "err.container.containerd_selectors_runtime",
            "err.container.native_spawn",
            "err.container.prune_selector_runtime",
            "err.container.prune_unsupported",
            "err.container.prune_docker_scope",
            "err.container.prune_buildkit_scope",
            "err.container.prune_builder_runtime",
            "err.container.prune_context_runtime",
            "err.container.invalid_docker_context",
            "err.container.docker_context_unavailable",
            "err.container.docker_context_mismatch",
            "err.container.prune_builder_unavailable",
            "err.container.prune_target_identity",
            "err.container.prune_docker_endpoint_unsupported",
            "err.container.prune_buildkit_execute_unsupported",
            "err.container.prune_preview_mismatch",
        ] {
            let &(english, chinese) = catalog.get(key).unwrap_or_else(|| panic!("missing {key}"));
            assert!(!english.is_empty(), "missing English for {key}");
            assert!(!chinese.is_empty(), "missing Chinese for {key}");
            assert_ne!(english, chinese, "Chinese is not translated for {key}");
            assert_eq!(
                placeholders(english),
                placeholders(chinese),
                "placeholder mismatch for {key}"
            );
        }
    }

    fn placeholders(message: &str) -> Vec<&str> {
        let mut result = Vec::new();
        let mut rest = message;
        while let Some(open) = rest.find('{') {
            rest = &rest[open + 1..];
            let Some(close) = rest.find('}') else {
                break;
            };
            result.push(&rest[..close]);
            rest = &rest[close + 1..];
        }
        result.sort_unstable();
        result
    }

    /// Production source of every workspace crate, test code cut away.
    ///
    /// A key mentioned only by a test is not in use, so test modules are
    /// dropped: files that are test-only by name, and everything from a
    /// file's first `#[cfg(test)] mod` on (where this repo keeps its tests).
    fn production_sources() -> Vec<(std::path::PathBuf, String)> {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let mut sources = Vec::new();
        for entry in walkdir::WalkDir::new(crates) {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy();
            let in_src = path.components().any(|part| part.as_os_str() == "src");
            if !in_src
                || path.extension().is_none_or(|extension| extension != "rs")
                || name == "catalog.rs"
                || name.ends_with("tests.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let production = match text.find("\n#[cfg(test)]\nmod ") {
                Some(start) => text[..start].to_string(),
                None => text,
            };
            sources.push((path.to_path_buf(), production));
        }
        sources
    }

    /// The catalog and the code must name the same keys.
    ///
    /// Both directions fail silently at runtime. A key the code asks for but
    /// the catalog lacks prints the key itself (`err.something`) to the user,
    /// and a key nothing asks for is dead text that drifts from the code it
    /// once described -- 21 such keys had piled up, among them a second,
    /// unused set of trust-state labels. Keys are therefore always written as
    /// whole string literals; building one with `format!` would hide it from
    /// this check, and from anyone searching for where a message comes from.
    #[test]
    fn catalog_keys_and_code_references_match() {
        let catalog = build();
        let prefixes: std::collections::BTreeSet<&str> = catalog
            .keys()
            .filter_map(|key| key.split_once('.').map(|(prefix, _)| prefix))
            .collect();
        let literal = regex::Regex::new(r#""([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)""#).unwrap();
        // Dotted literals that share a catalog prefix but are not message keys.
        // Each one is a config path named in a diagnostic.
        const NOT_KEYS: &[&str] = &["task.roots", "global.npmrc"];

        let mut referenced = std::collections::BTreeSet::new();
        let mut undefined = Vec::new();
        for (path, source) in production_sources() {
            for capture in literal.captures_iter(&source) {
                let key = capture.get(1).unwrap().as_str();
                let prefix = key.split_once('.').unwrap().0;
                if !prefixes.contains(prefix) || NOT_KEYS.contains(&key) {
                    continue;
                }
                if catalog.contains_key(key) {
                    referenced.insert(key.to_string());
                } else {
                    undefined.push(format!("{key} ({})", path.display()));
                }
            }
        }
        let mut unused: Vec<_> = catalog
            .keys()
            .filter(|key| !referenced.contains(**key))
            .collect();
        unused.sort_unstable();
        undefined.sort_unstable();
        undefined.dedup();

        assert!(
            undefined.is_empty(),
            "code references keys missing from the catalog:\n  {}",
            undefined.join("\n  ")
        );
        assert!(
            unused.is_empty(),
            "catalog keys no production code references:\n  {}",
            unused
                .iter()
                .map(|key| key.to_string())
                .collect::<Vec<_>>()
                .join("\n  ")
        );
    }
}
