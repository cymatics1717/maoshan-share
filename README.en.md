# 茅山分享 · Maoshan Share

[简体中文](README.md) | **English**

Maoshan Share is a cross-platform file/folder/text/clipboard sharing tool
similar to LocalSend. All traffic runs over
[Eclipse Zenoh](https://zenoh.io/); the UI is built with Rust +
[Slint](https://slint.dev/), copying the LocalSend desktop layout and
following the macOS Sequoia system appearance (system-blue primary color,
grouped cards, automatic light/dark switching). The three front ends
sharing one Slint UI (desktop / Android / iOS) automatically switch the
left navigation to bottom tabs on narrow portrait screens.

## Architecture

```
apps/desktop        Slint desktop app (Windows / macOS / Linux)
apps/android        Android shell (NativeActivity + Rust cdylib, shares the desktop UI source)
apps/ios            iOS simulator shell (staticlib + main.m, shares the desktop UI source)
apps/web            Web client plan (shell not yet built)
crates/maoshan-net  Zenoh engine: discovery, handshake, multi-NIC sharded transfer, window flow control + retransmission, zenohd route reconnect
crates/maoshan-core Platform-agnostic layer: wire-protocol models, Ed25519 identity, X25519+ChaCha20-Poly1305, device aliases
scripts/            Per-platform build scripts (macOS app bundle / dual Linux builds / Android APK / iOS simulator)
```

Note: `apps/android/src/lib.rs` and `apps/ios/src/lib.rs` are copies of the
desktop `apps/desktop/src/main.rs` (entry points and platform stubs differ);
keep them in sync when changing desktop logic.

## UI and interaction

- **Layout**: on wide desktop windows, a left navigation list (Receive / Send / Settings) with content on the right; below 600px window width (phone portrait) the sidebar hides and a bottom tab bar appears. Column widths, device cards, history-table columns, and dialog widths all shrink with the screen width (`min()` responsive sizing).
- **Receive page**: a big circular receive button in the center with a pulse-ring animation while waiting; clicking toggles receiving (the button shows waiting/paused state); clicking the name/system-info area below expands NIC info (IP → endpoint, networking mode); the fingerprint is shown just below the system-info line.
- **Send page**: Choose files / Choose folder / Add text / Clipboard content (text is preferred; with no text it automatically reads a clipboard image); clicking anywhere on a nearby-device card sends (when items are selected — otherwise it expands), and only the `+` icon toggles expansion (reachable addresses, all endpoints, device fingerprint). Dragging files or folders from Finder/the file manager anywhere onto the window also adds them to the pending list and jumps to the Send page (native drag-and-drop subclass bridging on macOS, see "Known limitations").
- **Confirm & success dialogs**: an incoming transfer first shows a confirmation dialog (Reject / Accept); a successful transfer (sent or received) shows one unified "received successfully" dialog that **auto-closes after 1 second** and resets the session state, or closes immediately via its Close button; clipboard content is written straight to the system clipboard (images as decoded images), files/folders are revealed in the system file manager.
- **Transfer history**: sends and receives share one table, shown at the bottom of both the Receive and Send pages with synchronized data and expansion state; records carry direction, peer, content kind and name, size and time, and the last 50 entries are persisted to disk. Clicking the header collapses/expands it (collapsed by default, auto-expands when a transfer completes); the expanded height grows naturally with the record count and the whole page scrolls (the Receive page has a page-level scroll bar; the table itself has no inner scroll bar).
- **Status bar**: dynamic hints are concentrated in the bottom status bar (e.g. the "select something first…" reminder on the Send page with nothing selected, transfer results, failure reasons) instead of always-visible explainer text on the pages.

## Protocol (v1)

Zenoh keyspace:

| Key | Meaning |
|---|---|
| `maoshan/v1/device/<id>/announce` | Liveliness token (device appears/disappears) |
| `maoshan/v1/device/<id>/info` | Queryable returning Ed25519-signed device info |
| `maoshan/v1/transfer/<tid>/meta` | Transfer metadata (file/folder/text/clipboard, signed) |
| `maoshan/v1/transfer/<tid>/hello` | Receiver ECDH handshake reply / rejection |
| `maoshan/v1/transfer/<tid>/chunk/data` | Encrypted chunks (256 KiB; sequence number in the payload header) |
| `maoshan/v1/transfer/<tid>/progress` | Receiver cumulative progress (flow-control window) |
| `maoshan/v1/transfer/<tid>/nack` | Missing-chunk list; the sender retransmits only the missing chunks |
| `maoshan/v1/transfer/<tid>/done` / `ack` | Completion and verification (SHA-256) |

- **Discovery**: zero-configuration by default (see below) — Zenoh peer multicast+gossip auto-meshes, listen endpoints are enumerated per NIC, plus a liveliness subscription and periodic wildcard `info` queries; optionally a zenohd route for cross-LAN/WAN (client mode).
- **Security**: a persistent Ed25519 identity per device (`~/.config/maoshan-share/identity.key`, 0600); fingerprint = SHA-256 of the public key (TOFU-pinned, changes are refused); announce/meta are signed; each transfer derives a session key from ephemeral X25519 ECDH and encrypts chunks with ChaCha20-Poly1305 (nonce+AAD bound to tid/seq); zenohd can additionally be configured with TLS endpoints for transport-layer TLS.
- **Content kinds**: `file`, folders (tarred by the sender, safely unpacked by the receiver; on unpack failure the `.tar` is kept and the failure is reported clearly), `text`, `clipboard` (text or PNG image; written directly to the system clipboard on desktop receivers, saved as files on mobile).
- **Transfer reliability and speed**: sender-side window flow control (at most ~32 chunks in flight, the receiver reports progress every 8 chunks) avoids burst-push congestion drops; after `done`, missing chunks are retransmitted from the NACK list (up to 5 rounds), and success requires the checksum to pass. Chunks reuse a single declared Publisher (sequence number in the payload header).
- **Multi-NIC parallelism**: a single large file (≥4 MiB) is sharded in parallel across same-subnet NIC pairs — IPv4 paired by /24, IPv6 by /64 — using up to 3 auxiliary Zenoh sessions bound to source IPs (`#bind`) besides the main session; chunks are distributed round-robin by sequence number and merged in order by the receiver. Router (client) mode and IPv6 link-local addresses do not participate in pairing.
- **QR sharing**: the Receive page generates a `maoshan://v1?router=…&device=…&fp=…` QR code; scanning or pasting it on the other side auto-fills the zenohd route and discovers across networks; clicking the blank backdrop of the scan dialog closes it.

## Device aliases and system info

- At startup a Docker/Ubuntu-style alias is randomly assigned (`Adjective Scientist` in Title Case, no underscores, e.g. `Brave Turing`, `Magical Kepler`); until a custom name is saved in Settings it rotates on every launch, and stays fixed once the user renames and saves. The alias is only a display name; the stable identity remains the device id and Ed25519 fingerprint.
- The device-info string includes OS version and codename, e.g. `macOS 15.8.5 Sequoia · x86_64` (macOS via `sw_vers` + a codename table; Linux from `/etc/os-release` VERSION_ID and the parenthesized codename; Android via getprop), shown identically in the peer device row and its expanded details.

## Networking and zero-configuration meshing

Works out of the box: open both ends on the same LAN with no configuration filled in and they auto-discover and transfer. Default policy of `zenoh_config()` (`crates/maoshan-net/src/lib.rs`):

| Item | Default |
|---|---|
| Mode | `peer` self-meshing whenever no route is configured; filling in a zenohd auto-switches to `client` routed mode (verified: two peers on the same router cannot reach each other, clients can) |
| Listening | One `tcp/<nic-ip>:17447` per NIC (IPv6 bracketed, e.g. `tcp/[2409::1]:17447`; dual-loopback fallback when there are no addresses) |
| Multicast scouting | On: IPv4 group `224.0.0.224:7446`; IPv6-only hosts switch to `[ff02::7446]:7446`; `autoconnect=[router,peer,client]`, `always` strategy |
| Gossip | On, including multi-hop propagation, `autoconnect=[router,peer,client]`, `always` strategy |
| Fault tolerance | `listen/connect exit_on_failure=false`: a busy port (two instances on one machine) or an unreachable router never blocks session setup; the remaining paths mesh automatically |
| zenohd uplink | A non-empty router endpoint auto-attaches in client mode (`connect/endpoints`, failure-tolerant with background retries); sources: Settings field / QR invite paste / `MAOSHAN_ROUTER=tcp://…` env var. Router-attached devices reach each other; pure peers use LAN self-meshing — the two discovery domains differ, so cross-domain requires both ends on the same zenohd or on the same LAN |

Note: at the Zenoh layer, multicast scouting uses a single (auto-selected) NIC; multi-NIC coverage is completed by per-NIC listen endpoints plus gossip multi-hop; cross-subnet/WAN must go through a zenohd uplink (same keyspace, invisible to peers). Tailscale/WireGuard virtual NICs are enumerated as ordinary NICs and take part in discovery (IPv4 CGNAT addresses are not specially filtered), but tunnels do not forward multicast by default — for cross-tunnel discovery, set the zenohd route endpoint to the peer's in-tunnel address.

## Cross-WAN (zenohd router)

```sh
zenohd --listen tcp/0.0.0.0:7447        # router node (on a router/VPS)
# Fill tcp://<router-ip>:7447 in "Settings" on both ends (leaving it empty
# only affects cross-network use, not the LAN), or invite the peer by
# scanning the Receive page QR code, or distribute via MAOSHAN_ROUTER.
```

The web client joins the same keyspace over zenohd's WebSocket listener (`tcp/0.0.0.0:10000` → ws); see `apps/web/`.

## Running and building

```sh
# macOS: build the app bundle (ad-hoc signed; Local Network permission bound to the bundle id)
./scripts/build-macos-app.sh            # artifact target/release/MaoshanShare.app; launch with `open`
# Linux: produces both a glibc dynamic build and a musl static build in one run (zigbuild, see script header)
./scripts/build-linux-x64.sh            # artifacts dist/MaoshanShare-linux-x64{,-musl}
# Native Linux machines can also just cargo build --release
# Android APK (see apps/android/README.md) / iOS simulator (see apps/ios/README.md)
cargo run -p maoshan-desktop --release   # bare desktop run (system fonts/permissions follow the app bundle)
```

Two instances on one machine: when the listen port collides, multicast connect provides the fallback, or fill in a zenohd route in Settings.

## Platform status

| Platform | Status |
|---|---|
| macOS desktop | ✅ Slint app (app-bundle build, native-subclass drag-and-drop bridging) |
| Linux desktop | ✅ Native builds run; dual release builds above (glibc default / musl for Alpine) |
| Windows desktop | ✅ Binary built (`dist/MaoshanShare.exe`) |
| Android | 🚧 APK shell built (shares the desktop UI, bottom tabs + system fonts in portrait); system file picking (SAF) and clipboard read/write not yet wired (buttons are stubs; received files still land on disk normally) |
| iOS | 🚧 Simulator shell built (shared desktop UI, bottom tabs, system fonts); device build/signing not done; file picking and clipboard are likewise unwired stubs |
| Web (WASM) | 🚧 Core compiles to `wasm32-unknown-unknown`; the Web UI shell is not built yet (planned via zenohd WebSocket, see `apps/web/`) |
| Bluetooth discovery | 🚧 `DiscoverySource` trait and GATT reserved bits defined; BLE scanning needs each platform's native API ( differing Bluetooth permission models), so the desktop version returns empty results and logs it |
| Zigbee / serial IoT | 🚧 `--features serial` can enumerate coordinator serial ports; Zigbee transparent-frame firmware integration follows the coordinator model in use |

## Build verification

```sh
cargo test --workspace                          # unit + dual-engine end-to-end (text/file/folder)
cargo check -p maoshan-core --target wasm32-unknown-unknown
# Android / iOS target checks: see their READMEs (NDK/Xcode toolchain requirements)
```

## Known limitations and notes

- **macOS Finder drag-and-drop**: Slint 1.19's winit backend does not forward OS file-drag events, so the desktop app subclassifies the window's contentView at runtime and registers itself as an `NSDraggingDestination` (silently skipped on failure); this path has no hover highlight. Linux/Windows use the same DropArea.
- **musl Linux build**: graphics libraries (libwayland/libX11) and fonts (libfontconfig) are runtime-dlopen'ed, so on glibc distros they cannot load and the window fails to come up (and system-font discovery inside the app degrades) — the musl build forces the X11 backend (pure-Rust x11rb, working via XWayland on Wayland sessions) and uses system fonts like every other build, aimed mainly at musl systems like Alpine; on Ubuntu/Debian use the glibc build (`MaoshanShare-linux-x64`).
- **Unwired mobile items**: file/folder picking, download-directory picking, and clipboard text/image read/write are still stubs on Android/iOS (the buttons do nothing but show an unavailable hint); received files land in the app sandbox normally.
- **Diagnostic logs**: the desktop app writes clipboard/transfer key events to `clipboard.log` in the config dir (bounded), and transfer records to `transfer-history.json` (latest 50).
- **Tailscale/WireGuard, WebRTC A/V, remote desktop**: none built in. Assessment: Tailscale/WG works over the system virtual NIC as-is (discovery needs a route endpoint, see above); A/V must go on WebRTC separately (signaling can reuse Zenoh, media over adaptive UDP, STUN/TURN needed on WAN); remote desktop can control/be controlled on the three desktop platforms, iOS cannot be controlled and Android input injection is API-limited — details in the roadmap.

## Roadmap

1. Android/iOS system file picking (SAF / UIDocumentPicker) and clipboard wiring, signed device builds.
2. Web client (Slint WASM + zenohd WebSocket; native WebRTC in the browser).
3. WebRTC audio/video calls (signaling over Zenoh, media over WebRTC, self-hosted TURN fallback on WAN).
4. Remote desktop (desktop-to-desktop control first, mobile/Web as controllers).
5. BLE broadcast discovery on all platforms + transparent-frame announce forwarding via Zigbee coordinators.
6. Resumable transfers, incremental folder manifests, large-file performance profiling (chunk progress and write throughput).
