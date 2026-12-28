# Web

Web 端的定位：浏览器通过 zenohd 的 WebSocket 接入同一个 Zenoh
keyspace（`maoshan/v1/...`），与桌面/移动端互通，不在浏览器内做组播发现。

```sh
# 路由节点同时监听 TCP(7447, 原生客户端) 与 WS(10000, Web 客户端)
zenohd --listen tcp/0.0.0.0:7447 --listen ws/0.0.0.0:10000
```

`maoshan-core`（协议/加密）可编译到 `wasm32-unknown-unknown`：

```sh
cargo check -p maoshan-core --target wasm32-unknown-unknown
```

Web UI 壳（Slint WASM 或 zenoh-web 前端）尚未生成；接入时在浏览器侧
以 client 模式连接 `ws://<zenohd>:10000`，并复用 core 的
`TransferMeta`/`HelloReply` 线协议即可。

补充说明（与桌面/移动端的关系）：

- 桌面、Android、iOS 共用同一份 Slint UI（窄屏自动切换底部页签，
  均使用各系统自带字体），Web 端将来复用同一 UI 时浏览器侧的
  文件选择走 `<input type=file>` / File System Access API，
  剪贴板走 Async Clipboard API（图片读写的权限受浏览器限制）。
- 浏览器无法建立系统级隧道或运行原生 VPN，Tailscale/WireGuard
  只能在服务端节点终结后经上述 WebSocket 中继接入；
  音视频通话若将来接入，浏览器使用原生 WebRTC、信令仍走 Zenoh。
