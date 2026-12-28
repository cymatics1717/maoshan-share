# 茅山分享 Maoshan Share — 技术设计方案

**简体中文** | [English](technical-design.en.md)

> 与当前代码实现对应的设计说明（2026-12）。实现状态标注：✅ 已实现，🚧 骨架/部分实现，⛔ 上游阻塞。

## 1. 概述

茅山分享是类似 LocalSend 的跨平台文件/文本/剪贴板分享工具，目标是在零配置下于同一局域网内自动发现并加密互传，同时可经 zenohd 路由跨局域网/公网发现。桌面 UI 布局照搬 LocalSend（左侧「接收 / 发送 / 设置」导航、接收页大圆按钮、发送页附近设备列表、设置页与二维码分享）。

设计原则：

- **零配置优先**：同一局域网打开两端即可自动成网，不需要手填任何地址；
- **安全默认开启**：设备身份、公告签名、传输加密全程启用，没有明文模式；
- **一份 UI、多端壳**：Slint 界面与 Zenoh 引擎上层逻辑跨平台复用，平台差异收敛在薄壳层（窗口事件循环、文件选择、剪贴板、网卡枚举）。

## 2. 总体架构

```
┌────────────────────────────────────────────────────────────┐
│ 表现层 (Slint UI, ui/main.slint，桌面/Android/iOS 共用)      │
│  接收页 / 发送页（设备列表+可展开卡片）/ 设置页 / 对话框       │
├────────────────────────────────────────────────────────────┤
│ 桌面壳 apps/desktop（winit 事件循环 + tokio 引擎线程）         │
│ Android 壳 apps/android（NativeActivity cdylib）             │
│ iOS 壳 apps/ios（staticlib + main.m 启动）                   │
│ Web 壳 apps/web 🚧（仅骨架，见 §9）                          │
├────────────────────────────────────────────────────────────┤
│ maoshan-net（Zenoh 引擎）                                    │
│  发现（多播/gossip/liveliness/info 查询）· 收发状态机         │
│  同网段 lane 辅助会话 · 文件夹 tar 打包/解包                 │
├────────────────────────────────────────────────────────────┤
│ maoshan-core（平台无关层）                                   │
│  线协议模型 · Ed25519 身份 · X25519+ChaCha20-Poly1305 加密    │
├────────────────────────────────────────────────────────────┤
│ Eclipse Zenoh（会话/路由/传输）                              │
│  peer 局域网 mesh，或 client 接入 zenohd 路由（tcp/ws）       │
└────────────────────────────────────────────────────────────┘
```

| 模块 | 职责 |
|---|---|
| `crates/maoshan-core` | 设备/传输线协议模型、Ed25519 身份与指纹、X25519 ECDH + ChaCha20-Poly1305 分块加密、文件夹 tar 安全解包。纯 Rust 加密栈，可编到桌面/Android/iOS/WASM ✅ |
| `crates/maoshan-net` | Zenoh 引擎：会话配置（peer/client）、设备发现与名册（含过期清理）、info queryable、传输元数据状态机、逐网卡辅助数据面会话 |
| `apps/desktop` | Slint+winit 桌面应用（macOS/Windows/Linux 共用同一二进制源码），tokio 引擎线程 + UI 事件循环桥接 |
| `apps/android` | 独立工作区壳工程：cdylib + `android_main`，手动 APK 打包（无 Java 业务代码，系统 NativeActivity 加载）✅ |
| `apps/ios` | 独立工作区壳工程：staticlib + `main.m`，手动组装模拟器 .app ✅（构建通过，运行验证需 Apple Silicon 主机） |
| `apps/web` | 🚧 仅 Cargo/构建骨架，见 §9 |

## 3. 协议设计（v1）

Zenoh keyspace（`maoshan/v1/...`）：

| Key | 含义 |
|---|---|
| `maoshan/v1/device/<id>/announce` | liveliness token（设备出现/消失） |
| `maoshan/v1/device/<id>/info` | queryable，返回带 Ed25519 签名的设备信息 |
| `maoshan/v1/transfer/<tid>/meta` | 传输元数据（文件/文件夹/文本/剪贴板，签名） |
| `maoshan/v1/transfer/<tid>/hello` | 接收方 ECDH 握手回复 / 拒绝 |
| `maoshan/v1/transfer/<tid>/chunk/<seq>` | 加密分块（256 KiB） |
| `maoshan/v1/transfer/<tid>/done` / `ack` | 完成与校验（SHA-256） |

`DeviceInfo`（公告内容）：设备 id、显示名、平台型号、指纹、Ed25519 公钥、全部非环回网卡 IP、监听端点列表、是否经路由、能力列表、协议版本。

传输流程：

1. 发送方发布签名 `meta`（含文件名/大小/分片数/SHA-256/内容类型）；
2. 接收方验签 + 指纹比对后弹窗确认（或传输中自动接收由设置决定），回复 `hello`，携带临时 X25519 公钥；
3. 双方由 ECDH 派生会话密钥，发送方逐块加密发送 `chunk/<seq>`（数据面走 §6 的 lane 辅助会话）；
4. 全部发完发布 `done`，接收方核对 SHA-256 后回 `ack`，发送方据此标记完成。

内容类型：`file`、文件夹（发送端打 tar，接收端安全解包，拒绝绝对路径/`..` 穿越）、`text`、`clipboard`（收到后写入本机剪贴板，桌面端）。断点续传未实现（§10）。

## 4. 安全设计

- **设备身份**：每设备持久 Ed25519 身份（`identity.key`，桌面端存配置目录；Web 端因无文件系统用会话内确定性派生）。指纹 = 公钥 SHA-256。
- **TOFU 固定**：首次配对后固定指纹；同一设备 id 指纹变化直接拒绝（名册与传输两处校验）。
- **公告签名**：announce/info 与 transfer meta 均带 Ed25519 签名，拉取时验签后再入名册。
- **传输加密**：每笔传输临时 X25519 ECDH 派生会话密钥，Chunk 用 ChaCha20-Poly1305，nonce 与 AAD 绑定 tid/seq，防重放/乱序拼接。
- **完整性**：全文件 SHA-256 在 `done/ack` 阶段校验。
- **路由层可选 TLS**：zenohd 本身可配 TLS 端点，应用协议不依赖它。

## 5. 发现与组网

### 5.1 两种组网模式

| 模式 | 触发 | Zenoh 角色 | 发现域 |
|---|---|---|---|
| 局域网 peer（默认） | 未配置路由 | `peer`，多播+gossip 自组网，每块网卡各监听 `tcp/<ip>:17447` | 同网段多播域 |
| 路由 client | 设置页填写 zenohd / 扫码邀请 / `MAOSHAN_ROUTER` 环境变量 | `client` 接入 zenohd（tcp 7447 原生、ws 10000 Web） | 同一路由下的 client 互通 |

实测约束：两个 peer 挂同一 router 之间不互通，client 之间通；纯 peer 与 client 设备互相看不见。跨网段/公网必须都接同一 zenohd（同一 keyspace，对端无感知）。

### 5.2 链路层发现（Zenoh scouting）

- 多播组 `224.0.0.224:7446`（IPv6-only 环境用 `[ff02::7446]:7446`），gossip 多跳发现，autoconnect 策略 `always`；
- **多播接口显式绑定**（不用 `auto`）：`pick_multicast_ip` 优选——① 系统默认路由的源 IP（UDP connect 探测路由表）；② 私有 IPv4（`192.168/16` > `10/8` > `172.16/12`，后段常为 Hyper-V/WSL/Docker 虚拟网卡）；③ 全局 IPv6；CGNAT 段 `100.64/10`（Tailscale）永不优先。环境变量 `MAOSHAN_MULTICAST_INTERFACE=<ip>` 可强制指定，解决多网卡（Tailscale/虚拟网卡/双 LAN）选错问题；
- `listen/connect exit_on_failure=false`：端口被占（同机双开）、路由不可达都不阻断会话建立，后台自动重试。

### 5.3 应用层发现

1. 每台设备声明 liveliness token `device/<id>/announce`，他人订阅 `device/*/announce`：Put 触发拉 info（400ms 间隔重试 5 次），Delete 即摘除；
2. 每台在 `device/<id>/info` 挂 queryable，回复签名 `DeviceInfo`，拉取时验签后入名册；
3. 兜底全量扫描：每 2 秒 GET `device/*/info`（「刷新设备」按钮同路径），保证晚启动/漏 Put 的设备几秒内出现。

### 5.4 名册过期（幽灵设备清理）

名册只由 Delete 删除是不可靠的（进程被杀、链路骤断、订阅流中断都会丢 Delete）。实现：每次验签入库都刷新 last-seen 时间戳，每轮扫描后把超过 **10 秒**（约 3~4 轮扫描，容忍偶发慢响应）无应答的设备摘除并刷新 UI。代价：对端退出后最长约 10 秒才从列表消失。

### 5.5 可达地址判定（UI 展示）

设备卡片展示的「可达地址」由 `reachable_ips()` 按层级判定（要求对端确实在该 IP 上监听，除路由模式外）：

1. 同网段 lane 配对（与传输路径一致的配对规则）；
2. 同网段的其他对端 IP（如 Wi-Fi+有线双网卡）；
3. 双方都有全局 IPv6 时的对端全局 IPv6；
4. Tailscale 覆盖层：双方都有 `100.64/10` 地址时对端的 `100.x`；双方 ULA 同属一个 `/48`（Tailscale `fd7a:115c:a1e0::/48`）时对端的 ULA。

路由模式下对端只公告路由端点，上述规则改按 IP 层判定（传输仍走路由；「全部端点」一节展示真实传输端点）。

## 6. 传输数据面（lane 辅助会话）

发现走主会话；实际文件数据走 **aux 辅助会话**：对每个「本机 IP ↔ 对端 IP」同网段配对（IPv4 /24、IPv6 /64，端点主机必须与对端 IP 一致）建立一个绑定本机网卡（`#bind`）的 peer 会话直连对端监听端口。从而多网卡环境下数据走正确的物理链路（局域网直连而非绕管理网卡/Tailscale），meta/hello 仍走主会话。

## 7. 平台适配

### 7.1 网卡枚举（`maoshan-net/src/nic.rs`）

| 平台 | 方式 | 说明 |
|---|---|---|
| macOS / Linux | `pnet_datalink::interfaces()` | 过滤环回/未指定/多播/链路本地 |
| Windows | `GetAdaptersAddresses`（iphlpapi）手写 FFI | 不用 pnet：其 Windows 路径链接 WinPcap/Npcap 的 `Packet.dll`，普通用户机器没有会导致 exe 加载失败。注意 `IP_ADAPTER_UNICAST_ADDRESS.Address` 是 `SOCKET_ADDRESS`（指针+长度），必须解引用内嵌指针读 sockaddr |
| WASM | 空列表 | 浏览器无 LAN 枚举，靠 WS 路由发现 |

### 7.2 桌面端

- macOS：`scripts/build-macos-app.sh` 生成 ad-hoc 签名 `.app`（bundle id `org.maoshan.share`，含本地网络权限描述），zip 进 `dist/`；
- Windows：`cargo-zigbuild` 以 `x86_64-pc-windows-gnu` 交叉编译，GUI 子系统（`windows_subsystem`），只依赖系统 DLL；
- Linux：`x86_64-unknown-linux-musl` 全静态二进制（zigbuild）。fontconfig 走 dlopen（`fontique/fontconfig-dlopen` feature）——链接期不绑 C 库，运行时目标机需有 `libfontconfig.so.1`；无图形会话（SSH/容器无 `DISPLAY`）时窗口创建失败会友好报错，`xvfb-run` 可无头运行。

### 7.3 Android ✅

独立工作区壳工程 `apps/android`：cdylib + 系统 `NativeActivity`（无 Java 业务代码，仅一个占位 Stub 类满足 dex 要求）+ 手动 APK 打包（aapt2/zipalign 16K 页/apksigner 调试签名）。要点：

- 配置/身份存 App 内部数据目录（`AndroidApp::internal_data_path`）；
- 文件选择（SAF）、系统剪贴板读写目前是桩（返回不支持），文本发送可用；
- Skia 预编译对象引用已被新版 libc++ 删除的 `std::__ndk1::__hash_memory` 符号：壳工程自带一份实现链接进 .so，并打包 NDK 的 `libc++_shared.so`；
- 已在 x86_64 模拟器上验证安装启动（arm64 为正式产物）。

### 7.4 iOS ✅（构建）/ 🚧（运行验证）

独立工作区壳工程 `apps/ios`：Rust staticlib 导出 `maoshan_ios_main`，`main.m` 调用后由 Slint/winit 后端拉起 `UIApplicationMain`；脚本手动链接框架组装模拟器 `.app` 并 ad-hoc 签名。arm64 模拟器包只能在 Apple Silicon 主机的模拟器运行（本机 Intel 验证了包结构但装不上）；真机还需正式签名与描述文件。

### 7.5 Web ⛔ 上游阻塞

`maoshan-core` 可编 `wasm32-unknown-unknown` ✅。完整 Web 客户端被 zenoh 1.10.2 卡住：其 `zenoh-link-ws` 组件无条件依赖 tokio 的 `net` + `rt-multi-thread`，而 mio 对 wasm32-unknown-unknown 是编译期错误（只有 WASI/Emscripten 支持），与打开哪些 feature 无关。`apps/web` 已备好待上游修复目标门控后继续：届时以 client 模式连 `ws://<zenohd>:10000`，禁用多播，身份用会话内确定性派生。

## 8. UI 设计

- Slint 布局照搬 LocalSend 桌面端：176px 左侧导航（接收/发送/设置）、接收页大圆按钮、发送页设备列表、设置页分区卡片、接收页二维码邀请（`maoshan://v1?router=…&device=…&fp=…`）；
- 设备卡片：点击展开/收起（−/+ 标记，与设置页卡片同款：分隔线 + 分区标签「可达地址 / 全部端点 / 设备指纹」逐行展示；发送仍点「发送」按钮）；同一时间只展开一台；折叠高度固定（内边距+标题行），不被 ScrollView 拉伸；
- 卡片文字可选中复制（桌面端）：`Text` 无选区支持，统一用只读 `TextInput` 封装并在选区变化时自动写系统剪贴板（Slint 的 selection clipboard 在 Win/macOS 是空操作，故应用层镜像）；按钮/导航标签保持普通 Text 以免吞点击；
- Windows 默认字体走系统回退即可（2026-12 实测正常）；深色模式跟随系统（`Palette`）。

## 9. 状态与配置

| 项 | 位置/方式 |
|---|---|
| 设置（设备名、路由端点、下载目录、自动别名开关） | 桌面：`<config_dir>/maoshan-share/settings.json`；Android：App 内部目录；未保存过自定义名时每次启动轮换 Docker 风格别名（如 `Brave Turing`） |
| 设备身份 | 同目录 `identity.key`（桌面当 0600 存放；Android 在沙盒内） |
| 监听端口 | 引擎默认 `17447`（`EngineConfig::listen_port`），协议层可配，UI 未暴露 |
| 路由注入 | 设置页填写 / 二维码邀请粘贴 / 环境变量 `MAOSHAN_ROUTER` |
| 多播网卡强制 | 环境变量 `MAOSHAN_MULTICAST_INTERFACE=<ip>` |
| 事件通道 | UI ↔ 引擎：`EngineCommand`（SetAccepting/RefreshDevices/Restart/Respond/Send）与 `EngineEvent`（Status/LocalDevice/Devices/Incoming/…） |

## 10. 已知限制与路线图

| 项 | 状态 |
|---|---|
| 传输断点续传、文件夹增量清单 | 未实现（失败整单重传） |
| Web 浏览器客户端 | ⛔ 上游 zenoh wasm 门控（§7.5） |
| Android 系统文件选择（SAF）、系统剪贴板、竖屏布局适配 | 桩/未适配（桌面布局在竖屏会溢出，横屏/平板可用） |
| iOS 真机签名与上架配置 | 未做（模拟器包已构建） |
| 平台发现域互通 | peer 与 router-client 互不可见（Zenoh 本身语义），跨域需两端同接一个 zenohd |
| 蓝牙发现 / Zigbee 协调器 | 仅接口与保留位（`DiscoverySource`），桌面版返回空；`serial` feature 可枚举串口 |
| 多播单网卡 | 每会话只绑一块网卡，多播走错时用 `MAOSHAN_MULTICAST_INTERFACE` 指定，或走 zenohd |
