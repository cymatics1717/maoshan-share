# 茅山分享 Maoshan Share — 编译与部署说明

**简体中文** | [English](build-and-deploy.en.md)

> 面向构建者与部署者：各平台环境准备、构建命令、产物位置、运行与排障。技术原理见《技术设计方案》。

## 1. 产物总览（`dist/`）

| 产物 | 平台/架构 | 说明 |
|---|---|---|
| `MaoshanShare-macos-x64.zip` | macOS x86_64 | 内含 `MaoshanShare.app`（ad-hoc 签名），解压即用 |
| `MaoshanShare-windows-x64.zip` | Windows x86_64 | 内含 `MaoshanShare.exe`（GUI 子系统，仅依赖系统 DLL） |
| `MaoshanShare-linux-x64` / `.zip` | Linux x86_64 | musl 全静态二进制（fontconfig 运行时 dlopen，见 §5） |
| `MaoshanShare-android.apk` | Android arm64-v8a | 调试签名（不可直接上架），`adb install` 即用 |
| `MaoshanShare-ios-sim.zip` | iOS arm64 模拟器 | 内含 `.app`，需 Apple Silicon 主机模拟器安装；真机需正式签名（§8） |
| Web | — | 暂无产物（上游阻塞，§9） |

仓库内构建脚本：`scripts/build-macos-app.sh`、`scripts/build-android-apk.sh`、`scripts/build-ios-sim.sh`（各自把产物发布到 `dist/`）。

## 2. 通用环境

- Rust stable（`rustup`），首次按目标装 std：`rustup target add <target>`；
- 交叉编译 Windows/Linux 需要 Zig（实测 0.17.1）与 `cargo-zigbuild`：`cargo install cargo-zigbuild`；
- Android 需要 JDK 17 与 Android SDK（platforms、build-tools、NDK）；
- iOS 需要 Xcode（`xcodebuild`/`xcrun` 在 PATH）；
- 桌面与 Android 共用同一套 Slint 界面（`apps/desktop/ui/main.slint`）。

一键验证核心层：

```sh
cargo test
cargo check -p maoshan-core --target wasm32-unknown-unknown   # 需 rustup target add wasm32-unknown-unknown
```

## 3. macOS

```sh
rustup target add x86_64-apple-darwin   # Intel 主机；Apple Silicon 换 aarch64-apple-darwin
./scripts/build-macos-app.sh
```

产物：`target/release/MaoshanShare.app`，并自动打包 `dist/MaoshanShare-macos-x64.zip`。也可直接跑二进制：`cargo run -p maoshan-desktop --release`（无 bundle 时本地网络权限会归属父进程，不如 .app 稳定）。

## 4. Windows（在本机交叉编译）

```sh
rustup target add x86_64-pc-windows-gnu
cargo install cargo-zigbuild   # 一次即可
cargo zigbuild --release -p maoshan-desktop --target x86_64-pc-windows-gnu
cp target/x86_64-pc-windows-gnu/release/maoshan-desktop.exe dist/MaoshanShare.exe
zip -j dist/MaoshanShare-windows-x64.zip dist/MaoshanShare.exe
```

产物 `MaoshanShare.exe` 为 GUI 子系统、只依赖 Windows 系统 DLL，无需额外运行时。未签名，首次运行可能触发 SmartScreen 提示（选「仍要运行」），且要在 Windows 防火墙弹窗中允许「专用网络」，否则局域网发现会被拦（见 §11）。

## 5. Linux（musl 静态）

```sh
rustup target add x86_64-unknown-linux-musl
cargo zigbuild --release -p maoshan-desktop --target x86_64-unknown-linux-musl
cp target/x86_64-unknown-linux-musl/release/maoshan-desktop dist/MaoshanShare-linux-x64
chmod +x dist/MaoshanShare-linux-x64
zip -j dist/MaoshanShare-linux-x64.zip dist/MaoshanShare-linux-x64
```

说明：

- 目标选 musl 而非 glibc：交叉构建不需要 glibc sysroot，产物全静态、可在各发行版运行；fontconfig 已切 dlopen 路径（`Cargo.toml` 中 `fontique` 的 `fontconfig-dlopen` feature），链接期零 C 库依赖；
- 目标机运行依赖：图形会话（X11/Wayland，`DISPLAY`/`WAYLAND_DISPLAY`），以及系统 `libfontconfig.so.1` 与字体（中文字体如 `fonts-noto-cjk`），Debian/Ubuntu：`sudo apt install libfontconfig1 fontconfig fonts-noto-cjk`；
- 无界面环境（SSH/容器）直接运行会报「无法创建窗口」并退出，改用：`xvfb-run -a ./MaoshanShare-linux-x64`。

## 6. Android

```sh
./scripts/build-android-apk.sh
adb install -r dist/MaoshanShare-android.apk
adb shell am start -n org.maoshan.share/android.app.NativeActivity
```

脚本做的事：定位 SDK/NDK（默认 `~/Library/Android/sdk`，NDK 27）→ NDK clang 编 arm64 cdylib → aapt2 链接清单（package `org.maoshan.share`，系统 `NativeActivity`）→ 打入占位 `classes.dex`（包管理器拒绝无 dex 的 APK）→ `zipalign -P 16` → apksigner 调试签名到 `dist/MaoshanShare-android.apk`。关键适配：bundle NDK 的 `libc++_shared.so`，并在壳工程里自带 `std::__ndk1::__hash_memory` 实现（skia 预编译对象引用、新版 libc++ 已删除该符号），否则 dlopen 直接失败。

注意事项：

- 正式版是 arm64-v8a；x86_64 模拟器装不了 arm64 包（调试时用 `x86_64-linux-android` 目标同法另打测试 APK）；
- 调试签名包不能上架，正式发布需换正式 keystore 并改脚本签名参数；
- 系统文件选择（SAF）、系统剪贴板读写尚为桩；竖屏下桌面布局会溢出，横屏/平板可用。

## 7. 跨网部署（zenohd 路由）

同一局域网时不需要这节任何东西。跨网段/公网部署一个 zenohd 路由节点：

```sh
zenohd --listen tcp/0.0.0.0:7447 --listen ws/0.0.0.0:10000
```

然后两端任选其一注入路由端点 `tcp://<路由IP>:7447`：

- 设置页「网络与路由」填写后「保存并重连」；
- 接收页生成二维码，对方扫码/粘贴邀请链接自动填充；
- 环境变量（启动前）：`MAOSHAN_ROUTER=tcp://<路由IP>:7447 MaoshanShare`（Windows PowerShell：`$env:MAOSHAN_ROUTER="tcp://..."; .\MaoshanShare.exe`）。

注意：配了路由的设备切换为 client 模式；纯 peer 设备与 client 设备互相看不见——跨网段时两端都要接同一 zenohd。路由不可达不影响同局域网的 peer 发现（引擎后台自动重试）。

## 8. iOS

```sh
./scripts/build-ios-sim.sh
xcrun simctl install booted <解压目录>/MaoshanShare.app   # 需在 Apple Silicon 主机上运行模拟器
```

脚本：编 Rust staticlib（`aarch64-apple-ios-sim`，部署目标对齐 Info.plist 的 15.0）→ clang 链接 `main.m` 与框架（UIKit/CoreText/ImageIO 等，skia 需要）→ 组装 `.app` → ad-hoc 签名 → zip 到 `dist/MaoshanShare-ios-sim.zip`。

限制：Intel 主机无法运行 arm64 模拟器（已验证包结构与签名，本机装不上）；真机安装需 Apple 开发者签名与描述文件，把脚本中的 ad-hoc 签名换成正式证书、SDK 换 `iphoneos`、target 换 `aarch64-apple-ios` 即可。

## 9. WebAssembly（暂缺）

`maoshan-core` 可编 `wasm32-unknown-unknown`，但完整 Web 客户端目前编不出来：zenoh 1.10.2 的 `zenoh-link-ws` 无条件依赖 tokio 的 `net`/`rt-multi-thread`，mio 对 wasm32-unknown-unknown 直接编译报错。`apps/web` 已有 Cargo/构建骨架与 net 侧的 cfg 地基（pnet/tokio 按目标拆分）。待 zenoh 修复 wasm 目标的 feature 门控后，按骨架继续：浏览器以 client 模式连 `ws://<zenohd>:10000`（见 §7 的 ws 监听）。

## 10. 配置与数据位置

| 平台 | 设置/身份位置 |
|---|---|
| macOS | `~/.config/maoshan-share/`（`settings.json`、`identity.key`） |
| Windows | `%APPDATA%\maoshan-share\` |
| Linux | `~/.config/maoshan-share/` |
| Android | App 内部数据目录（`internal_data_path`）下同名文件 |

默认下载目录为用户下载目录下的 `MaoshanShare/`（Android 为内部目录下 `downloads/`），可在设置页改。改名并保存后设备名固定；未保存过自定义名时每次启动按 Docker 风格随机轮换别名。

## 11. 常见问题

| 现象 | 排查 |
|---|---|
| 搜不到局域网设备 | 两端同路由器同网段（非访客网、无 AP 隔离）；Windows 把网络设为「专用」并在防火墙允许该应用入站；虚拟机改桥接网卡（NAT 不通多播）；多网卡机器多播可能走错网卡，用 `MAOSHAN_MULTICAST_INTERFACE=<ip>` 强制（见技术设计 §5.2）；两边都点「刷新设备」 |
| 对端退出后还留在列表 | 正常消退时间约 10 秒（名册过期清理）；超过仍不消，重启本端 App |
| Linux 报「无法创建窗口」 | 没有图形会话：桌面会话内运行，或 `xvfb-run -a`（§5） |
| Linux 中文显示方框 | 目标机缺中文字体：装 `fonts-noto-cjk` 并确保 `libfontconfig.so.1` 可被 dlopen |
| Windows/macOS 首次运行被拦截 | 未签名二进制：SmartScreen 选「仍要运行」；macOS Gatekeeper 右键打开（.app 为 ad-hoc 签名） |
| 跨网段搜不到 | 两端必须都接同一 zenohd（§7）；只接一端时另一端仍是 peer 域，互不可见 |
| Android 扫不到同网设备 | Android 13+ 多播需 `CHANGE_WIFI_MULTICAST_STATE`（已在清单声明）；确认与对端同 Wi-Fi；应用内显示的本机监听端点应含所连 Wi-Fi 的 IP |
