# Android

Android 壳是桌面应用的同源副本：`src/lib.rs` 与桌面端 `main.rs` 同构
（改桌面逻辑时需同步到这里），UI 直接编译桌面端的 `ui/main.slint`
（见 `build.rs`），入口为 `android_main`（Slint Android Activity）。

## 构建 APK

```sh
./scripts/build-android-apk.sh   # 产物 dist/MaoshanShare-android.apk（debug 签名）
```

脚本要点：NDK clang 交叉编译 `aarch64-linux-android` cdylib、打包
`libc++_shared.so`、用 SDK 的 aapt2 链接 `AndroidManifest.xml` 并签名。
需要本机 Android SDK/NDK 与 JDK（keytool 生成 debug keystore）。

仅做类型检查时可直接：

```sh
export ANDROID_NDK_HOME=$HOME/Library/Android/sdk/ndk/27.2.12479018
NDK=$ANDROID_NDK_HOME
export CC_aarch64_linux_android=$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android21-clang
export CXX_aarch64_linux_android=$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android21-clang++
export AR_aarch64_linux_android=$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-ar
cargo check --offline --target aarch64-linux-android --manifest-path apps/android/Cargo.toml
# 注: Linux/Windows 下把 prebuilt 换成对应平台目录。
```

## 界面与字体

- 共享 UI 会按窗口宽度自适应：手机竖屏（<600px）自动隐藏左侧栏、
  改用底部页签（接收 / 发送 / 设置）；列宽、弹窗宽度同样按屏宽收缩。
- 字体使用 **Android 系统字体**（Roboto + 系统 CJK 回退），没有内嵌
  字体文件。设置/身份数据放在应用内部目录（`android_main` 注入路径，
  日志与传输记录同桌面端）。

## 未接线项（当前桩行为）

- 系统文件/文件夹选择（SAF）、下载目录选择：按钮目前无效果。
- 剪贴板文本/图片读写：读取与写入均为桩，界面给出不可用提示；
  通过局域网收到的文件/图片正常保存到应用下载目录。
- 拖放：Android 无访达式拖放入口，不适用（桌面端才有）。

接入系统能力时在 `src/lib.rs` 对应回调处经 JNI 调 Java 侧
ClipboardManager / SAF，再回填现有 `ShareItem` 流程即可，协议层无需改动。
