# Maoshan Share — Technical Design

[简体中文](technical-design.md) | **English**

> Design document matching the current implementation (2026-12). Status markers: ✅ implemented, 🚧 skeleton/partial, ⛔ blocked upstream.

## 1. Overview

Maoshan Share is a LocalSend-like cross-platform tool for sharing files, text, and clipboard content. Its goal is zero-configuration discovery and encrypted transfer on the same LAN, with optional discovery across networks via a zenohd router. The desktop UI layout follows LocalSend (left navigation "Receive / Send / Settings", the big receive circle, the nearby-device list on the Send page, and the Settings page with QR sharing).

Design principles:

- **Zero configuration first**: open both ends on the same LAN and they mesh automatically — no addresses to fill in;
- **Security on by default**: device identity, signed announcements, and transfer encryption are always on; there is no plaintext mode;
- **One UI, thin platform shells**: the Slint UI and the upper Zenoh engine logic are shared across platforms; platform differences are confined to thin shell layers (event loop, file picker, clipboard, NIC enumeration).

## 2. Architecture

```
┌────────────────────────────────────────────────────────────┐
│ Presentation (Slint UI, ui/main.slint, shared)             │
│  Receive / Send (device list + expandable cards) / Settings│
├────────────────────────────────────────────────────────────┤
│ Desktop shell apps/desktop (winit loop + tokio engine)     │
│ Android shell apps/android (NativeActivity cdylib)         │
│ iOS shell apps/ios (staticlib + main.m bootstrap)          │
│ Web shell apps/web 🚧 (skeleton only, see §9)              │
├────────────────────────────────────────────────────────────┤
│ maoshan-net (Zenoh engine)                                 │
│  discovery (multicast/gossip/liveliness/info queries)      │
│  transfer state machine · per-NIC auxiliary data sessions  │
│  folder tar packing / safe unpacking                       │
├────────────────────────────────────────────────────────────┤
│ maoshan-core (platform-agnostic layer)                     │
│  wire-protocol models · Ed25519 identity                   │
│  X25519 + ChaCha20-Poly1305 encrypted chunk transfer       │
├────────────────────────────────────────────────────────────┤
│ Eclipse Zenoh (sessions / routing / transport)             │
│  peer LAN mesh, or client via zenohd router (tcp/ws)        │
└────────────────────────────────────────────────────────────┘
```

| Module | Responsibility |
|---|---|
| `crates/maoshan-core` | Wire-protocol models for devices/transfers, Ed25519 identity and fingerprints, X25519 ECDH + ChaCha20-Poly1305 chunk encryption, safe folder-tar unpacking (rejects path traversal). Pure-Rust crypto; builds for desktop/Android/iOS/WASM ✅ |
| `crates/maoshan-net` | Zenoh engine: session config (peer/client), device discovery and roster (with expiry cleanup), info queryable, transfer-metadata state machine, per-NIC auxiliary data-plane sessions |
| `apps/desktop` | Slint+winit desktop app (one source for macOS/Windows/Linux), tokio engine thread bridged to the UI event loop |
| `apps/android` | Standalone-workspace shell: cdylib + `android_main`, hand-assembled APK (no Java app code; the system NativeActivity loads it) ✅ |
| `apps/ios` | Standalone-workspace shell: staticlib + `main.m`, hand-assembled simulator `.app` ✅ (builds; runtime verification needs an Apple Silicon host) |
| `apps/web` | 🚧 Cargo/build skeleton only, see §9 |

## 3. Protocol (v1)

Zenoh keyspace (`maoshan/v1/...`):

| Key | Meaning |
|---|---|
| `maoshan/v1/device/<id>/announce` | Liveliness token (device appearance/disappearance) |
| `maoshan/v1/device/<id>/info` | Queryable returning signed device info |
| `maoshan/v1/transfer/<tid>/meta` | Transfer metadata (file/folder/text/clipboard, signed) |
| `maoshan/v1/transfer/<tid>/hello` | Receiver ECDH handshake reply / rejection |
| `maoshan/v1/transfer/<tid>/chunk/<seq>` | Encrypted chunk (256 KiB) |
| `maoshan/v1/transfer/<tid>/done` / `ack` | Completion and verification (SHA-256) |

`DeviceInfo` (announcement payload): device id, display name, platform model, fingerprint, Ed25519 public key, all non-loopback NIC IPs, listen endpoints, via-router flag, capabilities, protocol version.

Transfer flow:

1. Sender publishes signed `meta` (file name/size/chunk count/SHA-256/content kind);
2. Receiver verifies the signature and fingerprint, prompts for acceptance (or auto-accepts per settings), and replies `hello` carrying a temporary X25519 public key;
3. Both sides derive the session key via ECDH; the sender encrypts and sends `chunk/<seq>` one by one (data plane over the §6 lane auxiliary sessions);
4. After the last chunk the sender publishes `done`; the receiver checks SHA-256 and replies `ack`, upon which the sender marks the transfer complete.

Content kinds: `file`, folder (sender tars it, receiver safely unpacks — absolute paths and `..` traversal are rejected), `text`, `clipboard` (written to the local clipboard on receipt, desktop). Resumable transfer is not implemented (§10).

## 4. Security design

- **Device identity**: a persistent Ed25519 identity per device (`identity.key`, stored in the config directory on desktop; on Web, deterministically derived in-session since there is no filesystem). Fingerprint = SHA-256 of the public key.
- **TOFU pinning**: the fingerprint is pinned after first pairing; a changed fingerprint for a known device id is refused (checked both in the roster and on transfers).
- **Signed announcements**: announce/info and transfer meta carry Ed25519 signatures, verified before entering the roster.
- **Transfer encryption**: each transfer derives a session key from ephemeral X25519 ECDH; chunks use ChaCha20-Poly1305 with nonce and AAD bound to tid/seq (replay/reorder resistant).
- **Integrity**: whole-file SHA-256 is verified at the `done`/`ack` stage.
- **Optional router TLS**: zenohd itself can be configured with TLS endpoints; the application protocol does not depend on it.

## 5. Discovery and networking

### 5.1 Two networking modes

| Mode | Trigger | Zenoh role | Discovery domain |
|---|---|---|---|
| LAN peer (default) | No router configured | `peer`, multicast+gossip mesh, listens on `tcp/<ip>:17447` on every NIC | Same multicast domain |
| Router client | Router endpoint filled in Settings / QR invite / `MAOSHAN_ROUTER` env var | `client` attached to zenohd (tcp 7447 native, ws 10000 web) | Clients of the same router reach each other |

Verified constraint: two peers attached to the same router do not interconnect, while clients do; pure-peer and client devices cannot see each other. Cross-subnet/WAN requires both ends on the same zenohd (same keyspace, invisible to peers).

### 5.2 Link-layer discovery (Zenoh scouting)

- Multicast group `224.0.0.224:7446` (`[ff02::7446]:7446` on IPv6-only hosts), gossip multi-hop discovery, autoconnect strategy `always`;
- **The multicast interface is bound explicitly** (not `auto`): `pick_multicast_ip` prefers, in order, ① the source IP of the OS default route (found by a UDP connect probe), ② private IPv4 (`192.168/16` > `10/8` > `172.16/12`, the last range usually being Hyper-V/WSL/Docker virtual adapters), ③ global IPv6; the CGNAT range `100.64/10` (Tailscale) is never preferred. `MAOSHAN_MULTICAST_INTERFACE=<ip>` forces a specific NIC — the escape hatch for multi-homed hosts (Tailscale/virtual adapters/dual LAN);
- `listen/connect exit_on_failure=false`: a busy listen port (two instances on one machine) or an unreachable router never blocks session establishment; Zenoh keeps retrying in the background.

### 5.3 Application-layer discovery

1. Each device declares a liveliness token `device/<id>/announce`; others subscribe to `device/*/announce`: a Put triggers an info fetch (retried 5× at 400 ms), a Delete removes the entry;
2. Each device serves a queryable at `device/<id>/info` returning signed `DeviceInfo`, signature-verified before joining the roster;
3. Fallback sweep: every 2 s a wildcard GET `device/*/info` (the "Refresh devices" button uses the same path), so late starters and missed Puts still appear within seconds.

### 5.4 Roster expiry (ghost cleanup)

Deleting solely on liveliness Delete is unreliable (killed process, abrupt link loss, dead subscriber stream all lose the Delete). Implementation: every verified insertion refreshes a last-seen timestamp, and each sweep drops entries unanswered for over **10 seconds** (roughly 3–4 sweep rounds, tolerating occasional slow replies) and refreshes the UI. Cost: a departed peer may linger up to ~10 s.

### 5.5 Reachable-address judgement (UI display)

The "reachable addresses" shown on a device card are computed by `reachable_ips()` in tiers (the peer must actually listen on that IP, except in router mode):

1. Same-subnet lane pairs (the same pairing the transfer path uses);
2. Further peer IPs on a subnet we also have (e.g. Wi-Fi + Ethernet on our LAN);
3. Peer global IPv6 addresses when we also have a global IPv6 (routed);
4. Tailscale overlay: the peer's `100.x` when we also have a `100.64/10` address, and the peer's ULA IPv6 when ours shares its `/48` (Tailscale's `fd7a:115c:a1e0::/48`) — host routes exist via the tunnel even though the addresses share no LAN subnet.

Router-attached peers announce only the router as their transport endpoint, so for them the same tiers are evaluated at IP layer only (transport still goes via the router; the "All endpoints" section shows the real transport endpoints).

## 6. Transfer data plane (lane auxiliary sessions)

Discovery runs on the main session; file data runs on **auxiliary sessions**: for each same-subnet "local IP ↔ peer IP" lane pair (IPv4 /24, IPv6 /64, endpoint host must equal the peer IP) a peer session bound to that local NIC (`#bind`) connects directly to the peer's listen endpoint. On multi-homed hosts the data therefore travels the correct physical path (direct LAN instead of a management NIC or tunnel), while meta/hello stay on the main session.

## 7. Platform adaptation

### 7.1 NIC enumeration (`maoshan-net/src/nic.rs`)

| Platform | Method | Notes |
|---|---|---|
| macOS / Linux | `pnet_datalink::interfaces()` | Loopback/unspecified/multicast/link-local filtered out |
| Windows | Hand-written FFI over `GetAdaptersAddresses` (iphlpapi) | pnet is avoided: its Windows path links Winpcap/Npcap's `Packet.dll`, which user machines lack — the exe would fail to load. Note `IP_ADAPTER_UNICAST_ADDRESS.Address` is a `SOCKET_ADDRESS` (pointer + length); the sockaddr must be read through the pointer |
| WASM | Empty list | Browsers have no LAN interfaces; discovery runs over the WebSocket client connection to zenohd |

### 7.2 Desktop

- macOS: `scripts/build-macos-app.sh` produces an ad-hoc-signed `.app` (bundle id `org.maoshan.share`, with local-network usage description), zipped into `dist/`;
- Windows: cross-built with `cargo-zigbuild` for `x86_64-pc-windows-gnu`, GUI subsystem (`windows_subsystem`), depends only on system DLLs;
- Linux: fully static `x86_64-unknown-linux-musl` binary (zigbuild). Fontconfig uses the dlopen path (`fontique/fontconfig-dlopen` feature) — no C library is bound at link time; the target needs `libfontconfig.so.1` at runtime. Without a graphical session (SSH/container with no `DISPLAY`), window creation fails with a friendly message and exit; `xvfb-run` runs it headless.

### 7.3 Android ✅

Standalone shell project `apps/android`: cdylib + system `NativeActivity` (no Java app code beyond a placeholder Stub class satisfying the dex requirement) + hand-assembled APK (aapt2 / zipalign 16K pages / apksigner debug signing). Key points:

- Config/identity live in the app internal data dir (`AndroidApp::internal_data_path`);
- System file picking (SAF) and system clipboard read/write are stubs for now; text sending works;
- Skia prebuilt objects reference the `std::__ndk1::__hash_memory` symbol that modern libc++ removed: the shell links its own implementation into the `.so` and bundles the NDK's `libc++_shared.so`;
- Verified installed and launching on an x86_64 emulator (arm64 is the release artifact).

### 7.4 iOS ✅ (build) / 🚧 (runtime verification)

Standalone shell project `apps/ios`: the Rust staticlib exports `maoshan_ios_main`, called from `main.m`; Slint's winit backend then drives `UIApplicationMain`. The build script links the required frameworks, assembles a simulator `.app`, ad-hoc signs it. The arm64 simulator bundle only runs on Apple Silicon hosts (this Intel host verified bundle structure but cannot install it); real devices additionally need a proper signing identity and provisioning.

### 7.5 Web ⛔ blocked upstream

`maoshan-core` builds for `wasm32-unknown-unknown` ✅. A full web client is blocked by zenoh 1.10.2: its `zenoh-link-ws` component depends on tokio's `net` + `rt-multi-thread` unconditionally, and mio is a compile error on wasm32-unknown-unknown (only WASI/Emscripten are supported) regardless of feature selection. `apps/web` holds the ready skeleton and the net-side cfg groundwork (pnet/tokio split per target); once zenoh gates its tokio features per target, the browser client connects in client mode to `ws://<zenohd>:10000` with multicast disabled and an in-session derived identity.

## 8. UI design

- The Slint layout follows the LocalSend desktop: 176px left navigation (Receive/Send/Settings), big receive circle, device list on Send, section cards on Settings, QR invite on Receive (`maoshan://v1?router=…&device=…&fp=…`);
- Device cards: click to expand/collapse (blue −/+ marker; same card anatomy as Settings sections — separator plus labelled sections "Reachable addresses / All endpoints / Device fingerprint" listed line by line; sending still uses the "Send" button). Only one card expands at a time; collapsed height is pinned so the ScrollView never stretches it;
- Card text is mouse-selectable and copyable (desktop): Slint `Text` has no selection, so card texts use a read-only `TextInput` wrapper and selection changes are mirrored into the system clipboard by the app (Slint's selection clipboard is a silent no-op on Windows/macOS);
- Dark mode follows the system (`Palette`).

## 9. State and configuration

| Item | Location / method |
|---|---|
| Settings (device name, router endpoint, download dir, auto-alias flag) | Desktop: `<config_dir>/maoshan-share/settings.json`; Android: same files in the app internal data dir. Until a custom name is saved and persisted, each launch rotates a Docker-style alias (e.g. `Brave Turing`) |
| Device identity | `identity.key` in the same directory (0600 on desktop; sandboxed on Android) |
| Listen port | Engine default `17447` (`EngineConfig::listen_port`), configurable in the protocol layer, not exposed in the UI |
| Router injection | Settings field / pasted QR invite / `MAOSHAN_ROUTER` environment variable |
| Forced multicast NIC | `MAOSHAN_MULTICAST_INTERFACE=<ip>` environment variable |
| Event channels | UI ↔ engine: `EngineCommand` (SetAccepting/RefreshDevices/Restart/Respond/Send) and `EngineEvent` (Status/LocalDevice/Devices/Incoming/…) |

## 10. Known limitations and roadmap

| Item | Status |
|---|---|
| Resumable transfer, incremental folder manifests | Not implemented (failed transfers restart from scratch) |
| Browser (WebAssembly) client | ⛔ upstream zenoh wasm gating (§7.5) |
| Android SAF file picking, system clipboard, portrait layout adaptation | Stub / not adapted (desktop layout overflows in portrait; landscape/tablet usable) |
| iOS device signing and store configuration | Not done (simulator bundle builds) |
| Discovery-domain interop | Peer and router-client devices cannot see each other (Zenoh semantics); cross-domain requires both ends on one zenohd |
| Bluetooth discovery / Zigbee coordinator | Interface and reserved bits only (`DiscoverySource`); desktop returns empty. The `serial` feature can enumerate serial ports |
| Single multicast NIC | One NIC per session; if multicast picks wrong, pin it with `MAOSHAN_MULTICAST_INTERFACE` or use zenohd |
