#!/bin/sh
# Build the Linux x64 desktop binary (glibc dynamic) and publish it to
# dist/MaoshanShare-linux-x64 (+ zip). Built via cargo-zigbuild on macOS.
#
# Do NOT build this as musl-static: winit's Wayland backend and fontique's
# fontconfig both dlopen glibc system libraries at runtime, which a musl
# static binary cannot load -- the result is "wayland library could not
# be loaded" at startup and tofu boxes for CJK text. The dynamic glibc
# binary runs on any mainstream Ubuntu/Debian-family desktop.
set -eu
cd "$(dirname "$0")/.."

mkdir -p dist

# --- glibc dynamic (canonical Linux build: Wayland + system fonts) ---
cargo zigbuild --release --target x86_64-unknown-linux-gnu \
    -p maoshan-desktop ${CARGO_FLAGS:-}
cp target/x86_64-unknown-linux-gnu/release/maoshan-desktop \
    dist/MaoshanShare-linux-x64
chmod +x dist/MaoshanShare-linux-x64
( cd dist && zip -q MaoshanShare-linux-x64.zip MaoshanShare-linux-x64 )
echo "built: dist/MaoshanShare-linux-x64"
file dist/MaoshanShare-linux-x64

# --- musl static (for Alpine/musl-libc systems; forces the X11 backend
# at runtime, see musl_linux_init; fonts are the system's, like every
# other build — nothing is embedded. Note:
# a musl-static binary cannot dlopen glibc libwayland/libX11, so on
# glibc distros (Ubuntu/Debian) use the glibc build above instead) ---
cargo zigbuild --release --target x86_64-unknown-linux-musl \
    -p maoshan-desktop ${CARGO_FLAGS:-}
cp target/x86_64-unknown-linux-musl/release/maoshan-desktop \
    dist/MaoshanShare-linux-x64-musl
chmod +x dist/MaoshanShare-linux-x64-musl
( cd dist && zip -q MaoshanShare-linux-x64-musl.zip MaoshanShare-linux-x64-musl )
echo "built: dist/MaoshanShare-linux-x64-musl"
file dist/MaoshanShare-linux-x64-musl
