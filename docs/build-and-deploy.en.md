# Maoshan Share — Build and Deployment Guide

[简体中文](build-and-deploy.md) | **English**

> For builders and deployers: environment per platform, exact build commands, artifact locations, runtime notes, and troubleshooting. For the design rationale, see the [Technical Design](technical-design.en.md).

## 1. Artifact overview (`dist/`)

| Artifact | Platform/arch | Notes |
|---|---|---|
| `MaoshanShare-macos-x64.zip` | macOS x86_64 | Contains `MaoshanShare.app` (ad-hoc signed); unzip and run |
| `MaoshanShare-windows-x64.zip` | Windows x86_64 | Contains `MaoshanShare.exe` (GUI subsystem, system DLLs only) |
| `MaoshanShare-linux-x64` / `.zip` | Linux x86_64 | Fully static musl binary (fontconfig dlopen'ed at runtime, §5) |
| `MaoshanShare-android.apk` | Android arm64-v8a | Debug-signed (not store-ready); `adb install` works |
| `MaoshanShare-ios-sim.zip` | iOS arm64 simulator | Contains the `.app`; needs an Apple Silicon host simulator; devices need proper signing (§8) |
| Web | — | No artifact yet (blocked upstream, §9) |

Build scripts in the repo: `scripts/build-macos-app.sh`, `scripts/build-android-apk.sh`, `scripts/build-ios-sim.sh` (each publishes into `dist/`).

## 2. General environment

- Rust stable (`rustup`); add each target's std with `rustup target add <target>`;
- Cross-building Windows/Linux needs Zig (tested: 0.17.1) and `cargo-zigbuild`: `cargo install cargo-zigbuild`;
- Android needs JDK 17 and the Android SDK (platforms, build-tools, NDK);
- iOS needs Xcode (`xcodebuild`/`xcrun` on PATH);
- Desktop and Android share one Slint UI (`apps/desktop/ui/main.slint`).

Sanity-check the core layers any time:

```sh
cargo test
cargo check -p maoshan-core --target wasm32-unknown-unknown   # needs rustup target add wasm32-unknown-unknown
```

## 3. macOS

```sh
rustup target add x86_64-apple-darwin   # Intel hosts; use aarch64-apple-darwin on Apple Silicon
./scripts/build-macos-app.sh
```

Output: `target/release/MaoshanShare.app`, automatically zipped to `dist/MaoshanShare-macos-x64.zip`. Running the bare binary (`cargo run -p maoshan-desktop --release`) also works, but without the bundle the Local Network permission attaches to the parent process instead of the app — the bundle is the stable choice.

## 4. Windows (cross-built on this machine)

```sh
rustup target add x86_64-pc-windows-gnu
cargo install cargo-zigbuild   # once
cargo zigbuild --release -p maoshan-desktop --target x86_64-pc-windows-gnu
cp target/x86_64-pc-windows-gnu/release/maoshan-desktop.exe dist/MaoshanShare.exe
zip -j dist/MaoshanShare-windows-x64.zip dist/MaoshanShare.exe
```

`MaoshanShare.exe` is a GUI-subsystem binary depending only on Windows system DLLs — no extra runtime to install. It is unsigned: first launch may trigger SmartScreen (choose "Run anyway"), and you must allow it through Windows Firewall on **Private** networks or LAN discovery will be blocked (§11).

## 5. Linux (musl static)

```sh
rustup target add x86_64-unknown-linux-musl
cargo zigbuild --release -p maoshan-desktop --target x86_64-unknown-linux-musl
cp target/x86_64-unknown-linux-musl/release/maoshan-desktop dist/MaoshanShare-linux-x64
chmod +x dist/MaoshanShare-linux-x64
zip -j dist/MaoshanShare-linux-x64.zip dist/MaoshanShare-linux-x64
```

Notes:

- The target is musl rather than glibc: cross-building needs no glibc sysroot and the artifact is fully static across distros. Fontconfig uses the dlopen path (`fontconfig-dlopen` feature in `Cargo.toml`), so there are zero C-library link-time dependencies;
- Target runtime needs: a graphical session (X11/Wayland — `DISPLAY`/`WAYLAND_DISPLAY` set), plus system `libfontconfig.so.1` and fonts (e.g. CJK fonts). Debian/Ubuntu: `sudo apt install libfontconfig1 fontconfig fonts-noto-cjk`;
- In headless environments (SSH/container) a direct run exits with a "could not create window" message. Use: `xvfb-run -a ./MaoshanShare-linux-x64`.

## 6. Android

```sh
./scripts/build-android-apk.sh
adb install -r dist/MaoshanShare-android.apk
adb shell am start -n org.maoshan.share/android.app.NativeActivity
```

What the script does: locate SDK/NDK (default `~/Library/Android/sdk`, NDK 27) → build the arm64 cdylib with the NDK clang → `aapt2 link` the manifest (package `org.maoshan.share`, system `NativeActivity`) → add a placeholder `classes.dex` (the package manager rejects dex-less APKs) → bundle the NDK `libc++_shared.so` → `zipalign -P 16` → apksigner debug-sign into `dist/MaoshanShare-android.apk`. Key adaptations: the shell links its own `std::__ndk1::__hash_memory` implementation (prebuilt Skia objects reference it; modern libc++ removed it) and bundles `libc++_shared.so`, without which dlopen fails at startup.

Notes:

- The release APK is arm64-v8a. An x86_64 emulator cannot install it; for emulator smoke tests, build the `x86_64-linux-android` variant the same way (the flow was verified that way: install, launch, UI renders);
- A debug-signed package cannot be published to a store; swap in a release keystore and adjust the signing parameters in the script for publishing;
- System file picking (SAF) and system clipboard read/write are stubs for now; the portrait layout overflows (landscape/tablet usable).

## 7. Cross-network deployment (zenohd router)

Nothing in this section is needed on a single LAN. For cross-subnet/WAN use, run one zenohd router node:

```sh
zenohd --listen tcp/0.0.0.0:7447 --listen ws/0.0.0.0:10000
```

Then inject the router endpoint `tcp://<router-ip>:7447` on both ends, by any of:

- Typing it in Settings → "Network & Router" and choosing "Save & reconnect";
- Scanning the QR invite on the receiver's page, or pasting an invite link (auto-extracts the router);
- Environment variable (before launch): `MAOSHAN_ROUTER=tcp://<router-ip>:7447` (PowerShell: `$env:MAOSHAN_ROUTER="tcp://..."; .\MaoshanShare.exe`).

Note: a configured router switches the device to client mode; peer-mode and client-mode devices cannot see each other — cross-subnet setups need **both** ends attached to the same zenohd. An unreachable router does not affect same-LAN peer discovery (the engine keeps retrying in the background).

## 8. iOS

```sh
./scripts/build-ios-sim.sh
xcrun simctl install booted <unzipped>/MaoshanShare.app   # simulator only runs on Apple Silicon hosts
```

The script builds the Rust staticlib (`aarch64-apple-ios-sim`, deployment target aligned with the Info.plist's 15.0), links `main.m` with the required frameworks (UIKit/CoreText/ImageIO etc. — Skia needs them), assembles the `.app`, ad-hoc signs it, and zips it to `dist/MaoshanShare-ios-sim.zip`.

Limitations: an Intel host cannot run arm64 simulator bundles (bundle structure and signature verified; installation is arch-blocked there). For a physical device, switch the script to the `iphoneos` SDK and `aarch64-apple-ios` target and replace the ad-hoc signature with a development/release certificate and provisioning profile.

## 9. WebAssembly (not yet available)

`maoshan-core` builds for `wasm32-unknown-unknown`, but a full web client cannot be built today: zenoh 1.10.2's `zenoh-link-ws` unconditionally depends on tokio's `net` and `rt-multi-thread`, and mio is a hard compile error on wasm32-unknown-unknown (only WASI/Emscripten targets are supported), regardless of feature selection. `apps/web` holds the Cargo/build skeleton and the net crate already carries the per-target cfg groundwork (pnet/tokio split). Once zenoh gates its tokio features per target, continue from the skeleton: the browser connects in client mode to `ws://<zenohd>:10000` (see the ws listener in §7), multicast disabled, identity derived in-session.

## 10. Configuration and data locations

| Platform | Settings/identity location |
|---|---|
| macOS | `~/.config/maoshan-share/` (`settings.json`, `identity.key`) |
| Windows | `%APPDATA%\maoshan-share\` |
| Linux | `~/.config/maoshan-share/` |
| Android | `maoshan-share/` under the app internal data dir |

The default download directory is `MaoshanShare/` under the user's Downloads folder (Android: `downloads/` under the internal data dir); it can be changed in Settings. Saving a custom device name in Settings fixes it permanently; until then each launch rotates a Docker-style alias.

## 11. Troubleshooting

| Symptom | Check |
|---|---|
| No LAN devices found | Both ends on the same router/SSID (not guest Wi-Fi, no AP/client isolation); on Windows set the network to **Private** and allow the app through the firewall; VMs must use bridged networking (NAT blocks multicast); on multi-NIC machines multicast may leave via the wrong NIC — pin it with `MAOSHAN_MULTICAST_INTERFACE=<ip>` (Design §5.2); click "Refresh devices" on both ends |
| A departed peer still listed | Normal expiry is ~10 s (roster TTL); if it persists, restart this end's app |
| Linux: "could not create window" | No graphical session: run inside a desktop session or under `xvfb-run -a` (§5) |
| Linux: Chinese text shows as boxes | Missing CJK fonts on the target: install `fonts-noto-cjk` and make sure `libfontconfig.so.1` can be dlopen'ed |
| First-run interception (Win/macOS) | Unsigned binaries: SmartScreen → "Run anyway"; macOS Gatekeeper → right-click → Open (the `.app` is ad-hoc signed) |
| Cross-subnet discovery fails | Both ends must attach to the same zenohd (§7); a single router-attached end remains invisible to peer-mode ends |
| Android cannot find LAN peers | Android 13+ multicast needs `CHANGE_WIFI_MULTICAST_STATE` (declared in the manifest); confirm both ends share the Wi-Fi; the app's Settings page should list the connected Wi-Fi IP among its local endpoints |
