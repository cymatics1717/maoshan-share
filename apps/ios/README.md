# iOS

iOS 壳是桌面应用的同源副本：`src/lib.rs` 与桌面端 `main.rs` 同构
（改桌面逻辑时需同步到这里），UI 直接编译桌面端的 `ui/main.slint`
（见 `build.rs`），入口为 `main.m` 调用的 `maoshan_ios_main`。

## 构建模拟器应用

```sh
./scripts/build-ios-sim.sh   # 产物 dist/MaoshanShare-ios-sim.zip（ad-hoc 签名）
xcrun simctl install booted <unzipped>/MaoshanShare.app
```

脚本要点：`aarch64-apple-ios-sim` 目标构建 Rust 静态库
（部署目标对齐 `Info.plist` 的 MinimumOSVersion）、clang 编译 `main.m`
并链接 UIKit/AppKit 框架。仅做类型检查时可直接：

```sh
cargo check --offline --target aarch64-apple-ios-sim --manifest-path apps/ios/Cargo.toml
```

## 界面与字体

- 共享 UI 会按窗口宽度自适应：手机竖屏（<600px）自动隐藏左侧栏、
  改用底部页签（接收 / 发送 / 设置）；列宽、弹窗宽度同样按屏宽收缩。
- 字体使用 **iOS 系统字体**（SF Pro + 系统 CJK 回退），没有内嵌字体文件。

## 未接线项与真机说明

- 系统文件/文件夹选择（UIDocumentPicker）、下载目录选择：按钮目前无效果。
- 剪贴板文本/图片读写：读取与写入均为桩，界面给出不可用提示；
  通过局域网收到的文件/图片正常保存到应用沙盒目录。
- 真机版（`aarch64-apple-ios` 设备目标）尚未构建：需要开发者签名、
  Provisioning 与 App Store/侧载流程；模拟器版不做界面限制。

接入系统能力时在 `src/lib.rs` 对应回调处经 FFI 调 UIKit 文档选择器与
UIPasteboard，再回填现有 `ShareItem` 流程即可，协议层无需改动。
