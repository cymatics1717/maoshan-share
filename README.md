# 茅山分享 Maoshan Share

一款简单、快速、安全的跨平台文件分享工具：把文件、文件夹、文字或剪贴板内容，
直接发给你局域网（或同一虚拟网络）里的另一台设备，无需账号、无需上传云端。

支持 Windows、macOS、Linux、Android、iOS，设备之间点对点加密传输。

## 界面预览

| 接收 | 发送 |
|---|---|
| ![接收页](docs/screenshots/receive.png) | ![发送页](docs/screenshots/send.png) |

| 设置 |
|---|
| ![设置页](docs/screenshots/settings.png) |

截图由 `cargo run --release -p maoshan-desktop --example screenshots` 离线渲染生成，数据为演示用示例。

## 核心功能

- **发送文件 / 文件夹**：点选或直接把文件、文件夹拖进窗口，选一台附近设备即可发送；
- **发送文字与剪贴板**：输入一段文字，或一键发送当前剪贴板里的文字和图片；
- **安全确认**：接收方会先看到确认弹窗，点「确认接收」才开始传输；
- **接收成功提示**：成功后自动弹出简短提示（1 秒后自动关闭），并在接收页留下记录；
- **传输记录**：收过和发过的每一笔都记在记录表里（方向、对方、内容、大小、时间），
  发送页和接收页同步显示，可展开/收起、滑动查看；
- **扫码连接**：接收页生成二维码，对方扫码即可跨网络找到这台设备；
- **大文件高速传输**：自动利用多块网卡并行传输，丢包会自动补发，传大文件也稳；
- **深浅色外观**：跟随系统外观自动切换（macOS Sequoia 风格）。

## 如何使用

### 接收文件

1. 打开应用，进入「接收」页面，看到大圆钮和脉冲动画就是在等待接收；
2. 对方选好内容并点你的设备后，屏幕中央会弹出确认窗：确认来源和内容无误后点「确认接收」；
3. 传输时底部显示进度；完成后自动弹出成功提示，文件直接保存到「下载/MaoshanShare」文件夹，
   并在文件管理器中定位打开。剪贴板内容（文字或图片）会直接进入系统剪贴板，按 `Ctrl/Cmd+V` 粘贴即可；
4. 点设备名称或下面的系统信息行可以展开查看本机网络信息（网卡地址、IP 与端口）；
5. 页面底部的「传输记录」默认收起，点表头展开看历史记录。

> 点击大圆钮可以暂停/恢复接收（暂停时不再弹出确认请求）。

### 发送文件

1. 进入「发送」页面；
2. 选择内容（任选其一或几样）：
   - **选择文件 / 选择文件夹**：用系统对话框一次选好；
   - **添加文本**：点该按钮后输入文字，点「加入待发送」；
   - **剪贴板内容**：先复制文字或截图，再点这个按钮自动加入；
   - **拖拽**：直接把文件或文件夹从访达/文件管理器拖进窗口，会自动跳到发送页并加入列表；
3. 选好后，在「附近的设备」里点对方设备卡片（或点右侧「发送」按钮）即可发出；
4. 发送完成会弹出成功提示，本次内容会同时记入传输记录。

底部状态栏会动态显示当前提示（如「先选择文件/文件夹/文本，再点击设备发送」）。

### 跨网络发送（可选）

不在同一局域网时，可以用以下任一方式让两台设备互相发现：

- **扫码连接**：接收方打开二维码，发送方扫码/粘贴邀请链接自动填入路由地址；
- **填写路由地址**：在「设置 → 网络与路由」里填入一台 zenohd 路由的地址
  （如 `tcp://192.168.1.10:7447`），两端都填同一个即可跨网；
- **已连接同一虚拟网络**（如 Tailscale/WireGuard）：直接把对端在虚拟网络里的
  地址填进上面的路由地址即可。

### 设置

「设置」页分三组可展开/收起的卡片：

- **基本信息**：设备名称（不改会自动生成好听的随机别名）、文件保存的下载目录；
- **网络与路由**：可选的 zenohd 路由地址与邀请链接粘贴框；
- **设备信息**：本机各网卡的监听地址、本机指纹、加密方式说明。

改完点「保存并重连」生效（设备改名与下载目录更换需重启应用）。

## 安装

从仓库的 `dist/` 目录获取各平台构建产物，或按下方源码构建生成：

| 平台 | 获取方式 |
|---|---|
| macOS | `MaoshanShare-macos-x64.zip`，解压得到 `MaoshanShare.app`，拖入应用程序后打开（首次会提示允许「本地网络」访问，点允许） |
| Linux（Ubuntu/Debian 等 glibc 系统，推荐） | `MaoshanShare-linux-x64.zip`，解压后运行 `./MaoshanShare-linux-x64` |
| Linux（Alpine/musl 系统） | `MaoshanShare-linux-x64-musl.zip`，功能同上（注意在 Ubuntu 上该版无法加载图形库，最佳在 musl 系统运行） |
| Linux aarch64（麒麟 V10 等 ARM64 glibc 系统） | 在 ARM64 设备上按下方源码构建生成 `target/release/maoshan-desktop` 后运行；已在麒麟 V10 SP1（飞腾 D2000 + 景嘉微显卡）实测可用 |
| Windows | `MaoshanShare-windows-x64.zip`，解压运行 `MaoshanShare.exe` |
| Android | `MaoshanShare-android.apk`，在手机上安装打开（调试签名） |
| iOS | `MaoshanShare-ios-sim.zip`（模拟器版，解压后用 `xcrun simctl install booted MaoshanShare.app` 安装） |

系统要求：桌面版需有正常的图形会话（Wayland/X11 或系统桌面），
Linux 版需要系统自带 Wayland/X11、字体配置等常见桌面库（Ubuntu 默认即有）。

## 常见问题

- **找不到对方设备**：确认两台设备在同一局域网（或已按上文配置路由/虚拟网络）、
  应用已允许本地网络访问、同在「接收」等待状态，然后在发送页点「刷新」。
- **对方收不到请求**：对方可能暂停了接收（圆钮显示「已暂停」），点一下圆钮恢复。
- **macOS 提示无法打开或无本地网络权限**：到「系统设置 → 隐私与安全性」里给应用
  允许本地网络与（剪贴板/文件操作所需的）相应权限后重新打开。
- **Linux 窗口打不开（提示无后端/图书馆加载失败）**：多半误用了 musl 版在
  Ubuntu 上运行，请改用 glibc 版 `MaoshanShare-linux-x64`；
  无图形界面环境（SSH/容器）请用 `xvfb-run -a ./MaoshanShare-linux-x64`。
- **Linux aarch64 窗口无反应（飞腾 + 景嘉微显卡）**：该机 ftg340 驱动的
  OpenGL 刷帧会挂死（连系统合成器都会卡住），请用软件渲染启动：
  `SLINT_BACKEND=software ./target/release/maoshan-desktop`；桌面合成器也请切到
  XRender（`ukui-kwinrc` 里 `Backend=XRender`，或运行景嘉微自带脚本
  `/opt/mwv207/usr/sbin/set-kwin-composite.sh XRender`）。
- **和旧版本能互传吗？**：可以，文件、文件夹、文字与剪贴板都可互通
  （旧版文件夹以 tar 方式发送，新版可正常接收；新版的流式文件夹发送需要两端都更新）。
  展开设备信息可以看到对方的应用版本，显示「未知（旧版本）」的是未上报版本的更早构建。
- **文件传到哪里了**：默认在系统的「下载/MaoshanShare」文件夹，接收成功时会自动
  在文件管理器中定位；可在设置里改下载目录。

## 从源码构建

需要 Rust 工具链（`rustup`），各平台一条命令：

```sh
# macOS（生成应用包）
./scripts/build-macos-app.sh            # 产物：target/release/MaoshanShare.app

# Linux x64（一次生成 glibc 与 musl 两个版本到 dist/）
./scripts/build-linux-x64.sh            # 产物：dist/MaoshanShare-linux-x64{,-musl}

# Linux aarch64（在 ARM64 设备上直接构建）
cargo build --release                   # 产物：target/release/maoshan-desktop

# Android APK（需要 Android SDK/NDK 与 JDK）
./scripts/build-android-apk.sh          # 产物：dist/MaoshanShare-android.apk

# iOS 模拟器（需要 Xcode）
./scripts/build-ios-sim.sh              # 产物：dist/MaoshanShare-ios-sim.zip

# 桌面裸运行与测试
cargo run -p maoshan-desktop --release
cargo test --workspace
```

## 技术概要

底层使用 Eclipse Zenoh 点对点通信：设备以 Ed25519 身份签名、指纹配对固定，
每笔传输用临时密钥加密分块，支持多播+gossip 自动发现、zenohd 路由跨网、
多网卡并行与缺块补发。协议细节与平台限制见源码注释（含 `crates/maoshan-core`
的线协议定义）与各子目录 README（`apps/android/`、`apps/ios/`、`apps/web/`）。
