# `osdk android`

管理 Android SDK 协议、共享 SDK root 索引和 AVD，不依赖 `sdkmanager` / `avdmanager`
完成这些管理动作。

## licenses

```bash
osdk android licenses show <TOOL> [--digest-only]
osdk android licenses status
osdk android licenses export --sdk-root <DIR>
```

- `show` 在下载前展示某 Android 包要求的协议；`--digest-only` 只打印 id 与摘要。
- `status` 查看已记录接受项。
- `export` 按许可 ID 合并目标 SDK root 的 `licenses/`：保留目标已有摘要，只追加缺少
  的摘要，按 ASCII 大小写不敏感去重。目标独有的许可文件原样保留。目标 SDK root 或
  `licenses/` 目录指回托管 SDK 的对应目录时，osdk 会提示无需导出。
- osdk 不会代替用户接受协议；安装时显式用 `-o accept-licenses=true` 或指定 id。
- 宽松版本前缀默认只在 stable channel 中解析；`channel=beta/dev/canary` 才会把对应非稳定渠道纳入候选。当前清单中 `android-emulator@37` 因此选择 stable 37.2.12，而不是 dev 37.3.2。
- 固定 API 36 时使用 `android-platforms = "=android-36"`。只有当前平台的 lock 条目与当前
  项目声明匹配时，裸 `osdk where android-platforms` 和激活才按 lock 中的完整 Android
  包名查找；缺失时运行 `osdk install` 恢复。
- 显式查询逐字相同的包名使用 `osdk where 'android-platforms@=android-36'`。省略 `=` 的
  `@android-36` 是前缀查询，精确包缺失时仍可返回已安装的 `android-36.1`。
- Android 内部同名 shim 有明确归属：R8 的 `d8/r8/retrace/resourceshrinker` 归 `android-build-tools`，`lld` 归 `android-ndk`；出现其他 owner 仍按冲突报错。

## sdk-root

```bash
osdk android sdk-root show
osdk android sdk-root repair
```

`show` 显示共享 SDK root 与预期条目；`repair` 为已安装包重写 Google 工具读取的
`package.xml` 索引。

`platform-tools` 和 `emulator` 在共享 root 下共用一个固定入口，多版本并存时指向最后
安装的版本。`osdk uninstall` 只移除指向被卸载版本的入口；入口仍指向其他已安装版本
时保留，SDK root 下的 `adb` 继续可用。卸载入口实际指向的版本才清空它。

## avd

```bash
osdk android avd list
osdk android avd create <NAME> --image <API;TAG;ABI> [--force] [--data-size 8G] [--sdcard-size 512M]
osdk android avd delete <NAME>
```

`create` 要求对应 system image 已安装；设备名会校验，不能逃逸 AVD home。Android 包
版本与平台条件写在 `[tools]`，具体 backend 名见工具请求 reference。
