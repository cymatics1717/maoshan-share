#!/bin/sh
# Build the iOS simulator app (.app) from the Rust staticlib and
# publish it zipped to dist/MaoshanShare-ios-sim.zip (ad-hoc signed;
# install with: xcrun simctl install booted <unzipped>/MaoshanShare.app).
# Requires Xcode + rustup target aarch64-apple-ios-sim.
set -eu
cd "$(dirname "$0")/.."

TARGET=aarch64-apple-ios-sim
# Match Info.plist MinimumOSVersion (ring's asm objects otherwise
# default to the SDK's deployment target, 26.0 here).
export IPHONEOS_DEPLOYMENT_TARGET=${IPHONEOS_DEPLOYMENT_TARGET:-15.0}
cargo build --release --target $TARGET \
    --manifest-path apps/ios/Cargo.toml ${CARGO_FLAGS:-}

SDK=$(xcrun --sdk iphonesimulator --show-sdk-path)
ARCH=arm64
APP=apps/ios/build/MaoshanShare.app
rm -rf apps/ios/build
mkdir -p "$APP"

# Compile main.m and link the executable against the Rust staticlib.
clang -arch $ARCH -isysroot "$SDK" -mios-simulator-version-min=15.0 \
    -c apps/ios/main.m -o apps/ios/build/main.o
clang -arch $ARCH -isysroot "$SDK" -mios-simulator-version-min=15.0 \
    apps/ios/build/main.o \
    apps/ios/target/$TARGET/release/libmaoshan_ios.a \
    -framework UIKit -framework Foundation -framework CoreGraphics \
    -framework QuartzCore -framework Metal -framework MetalKit \
    -framework AudioToolbox -framework SystemConfiguration \
    -framework Security -framework CoreFoundation \
    -framework CoreText -framework ImageIO \
    -framework UserNotifications \
    -liconv -lc++ \
    -o "$APP/MaoshanShare"

cp apps/ios/Info.plist "$APP/Info.plist"
codesign --force --deep --sign - "$APP"

mkdir -p dist
rm -f dist/MaoshanShare-ios-sim.zip
ditto -c -k --keepParent "$APP" dist/MaoshanShare-ios-sim.zip
echo "built: $APP"
echo "zipped: dist/MaoshanShare-ios-sim.zip"
