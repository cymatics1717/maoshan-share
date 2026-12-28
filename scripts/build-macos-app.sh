#!/bin/sh
# Build MaoshanShare.app (ad-hoc signed) so macOS treats the app as itself
# for TCC purposes (e.g. Local Network permission sticks to the bundle id
# org.maoshan.share instead of the launching parent process).
# Usage: scripts/build-macos-app.sh   (CARGO_FLAGS="--offline" supported)
set -eu
cd "$(dirname "$0")/.."

cargo build --release -p maoshan-desktop ${CARGO_FLAGS:-}

APP="target/release/MaoshanShare.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/maoshan-desktop "$APP/Contents/MacOS/maoshan-share"
chmod +x "$APP/Contents/MacOS/maoshan-share"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>MaoshanShare</string>
    <key>CFBundleDisplayName</key>
    <string>茅山分享</string>
    <key>CFBundleIdentifier</key>
    <string>org.maoshan.share</string>
    <key>CFBundleVersion</key>
    <string>0.1.0</string>
    <key>CFBundleShortVersionString</key>
    <string>0.1.0</string>
    <key>CFBundleExecutable</key>
    <string>maoshan-share</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>LSHasLocalizedDisplayName</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>茅山分享需要访问本地网络，以发现同一局域网内的其他设备并进行加密传输。</string>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$APP"
echo "built: $APP"
echo "launch: open $APP"

# Publish a zip of the app bundle to dist/ (ditto preserves the
# bundle structure, permissions, and ad-hoc signature).
mkdir -p dist
rm -f dist/MaoshanShare-macos-x64.zip
ditto -c -k --keepParent "$APP" dist/MaoshanShare-macos-x64.zip
echo "zipped: dist/MaoshanShare-macos-x64.zip"
