#!/bin/sh
# Build the Android APK (NativeActivity + Rust cdylib, no Java sources)
# and publish it to dist/MaoshanShare-android.apk (debug-signed).
# Requires: Android SDK/NDK under $ANDROID_HOME (default
# ~/Library/Android/sdk), JDK (keytool) for the debug keystore.
set -eu
cd "$(dirname "$0")/.."

SDK="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
NDK="${ANDROID_NDK_HOME:-$SDK/ndk/27.2.12479018}"
[ -d "$NDK" ] || NDK=$(ls -d "$SDK"/ndk/* | sort -V | tail -1)
BT=$(ls -d "$SDK"/build-tools/* | sort -V | tail -1)
PLATFORM=$(ls -d "$SDK"/platforms/android-* | sort -V | tail -1)
CLANG="$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android21-clang"

export CC_aarch64_linux_android="$CLANG"
export CXX_aarch64_linux_android="$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android21-clang++"
export AR_aarch64_linux_android="$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CLANG"

cargo build --release --target aarch64-linux-android \
    --manifest-path apps/android/Cargo.toml ${CARGO_FLAGS:-}

STAGE=apps/android/build-apk
rm -rf "$STAGE"
mkdir -p "$STAGE/lib/arm64-v8a"
cp apps/android/target/aarch64-linux-android/release/libmaoshan_android.so \
    "$STAGE/lib/arm64-v8a/"
# The cdylib links NDK libc++ symbols; bundle its shared runtime.
cp "$NDK/toolchains/llvm/prebuilt/darwin-x86_64/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so" \
    "$STAGE/lib/arm64-v8a/"

"$BT/aapt2" link -o "$STAGE/unsigned.apk" \
    -I "$PLATFORM/android.jar" \
    --manifest apps/android/AndroidManifest.xml
# Minimal classes.dex (package manager rejects dex-less APKs).
mkdir -p "$STAGE/classes"
javac -cp "$PLATFORM/android.jar" -d "$STAGE/classes" \
    apps/android/java/org/maoshan/share/Stub.java
"$BT/d8" --output "$STAGE" "$STAGE"/classes/org/maoshan/share/Stub.class
(cd "$STAGE" && zip -0 -qr unsigned.apk lib classes.dex)
"$BT/zipalign" -P 16 -f 4 "$STAGE/unsigned.apk" "$STAGE/aligned.apk"

KS="$HOME/.android/debug.keystore"
if [ ! -f "$KS" ]; then
    mkdir -p "$(dirname "$KS")"
    keytool -genkeypair -keystore "$KS" -storepass android -alias androiddebugkey \
        -keypass android -keyalg RSA -keysize 2048 -validity 10000 \
        -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi

mkdir -p dist
"$BT/apksigner" sign --ks "$KS" --ks-pass pass:android --key-pass pass:android \
    --out dist/MaoshanShare-android.apk "$STAGE/aligned.apk"
echo "signed: dist/MaoshanShare-android.apk"
"$BT/apksigner" verify dist/MaoshanShare-android.apk && echo "signature OK"
