#!/usr/bin/env bash
#================================================================================================
# Builds liblancer.so for Android with cargo-ndk and packages it into an APK with Gradle.
# Needs: cargo-ndk (`cargo install cargo-ndk`), the Rust Android targets
#   (`rustup target add aarch64-linux-android x86_64-linux-android`), ANDROID_NDK_HOME, gradle,
#   and the C libraries from `resources/_scripts/android-build-native.sh` (run it once first).
# Usage: resources/_scripts/android-build.sh [debug|release]   (default: debug)
#   ABIS="arm64-v8a" limits the build to the listed ABIs (default: arm64-v8a and x86_64)
#================================================================================================

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/android-env.sh"   # finds the SDK / NDK / JDK (override in android/local.env)
native="$(cd "$here/../.." && pwd)/target/android/native"
profile="${1:-debug}"
abis="${ABIS:-arm64-v8a x86_64}"

wpath() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }
fail() { echo "android-build.sh: $1" >&2; exit 1; }

command -v cargo-ndk >/dev/null 2>&1 || fail "cargo-ndk not found (cargo install cargo-ndk)"
[ -n "${ANDROID_NDK_HOME:-}" ] || fail "ANDROID_NDK_HOME is not set (path of the Android NDK)"
[ -d "$ANDROID_NDK_HOME" ] || fail "ANDROID_NDK_HOME does not exist: $ANDROID_NDK_HOME"
command -v gradle >/dev/null 2>&1 || fail "gradle not found"
[ -f "$native/VPX_VERSION" ] || fail "native libraries missing: run resources/_scripts/android-build-native.sh first"

case "$profile" in
  debug) cargo_flag=""; task="assembleDebug" ;;
  release) cargo_flag="--release"; task="assembleRelease" ;;
  *) fail "unknown profile '$profile' (debug or release)" ;;
esac

toolchain="$(ls -d "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/* | head -n 1)"
jni="$here/../../target/android/jniLibs"

cd "$here/../.."
# drop earlier libraries, so an ABI that is not built now cannot end up stale in the APK
rm -rf "$jni"
# one cargo-ndk run per ABI, because the C library paths differ per ABI
for entry in "arm64-v8a:aarch64-linux-android" "x86_64:x86_64-linux-android"; do
  abi="${entry%%:*}"; triple="${entry##*:}"
  [[ " $abis " == *" $abi "* ]] || continue
  [ -f "$native/$abi/lib/libopus.a" ] && [ -f "$native/$abi/lib/libvpx.a" ] || fail "native libraries missing for $abi: run resources/_scripts/android-build-native.sh"
  # variables are overridden here, so the Windows/Linux values in .cargo/config.toml [env] do not apply;
  # cargo and its build scripts are Windows programs, so they get C:/... paths (bash itself reads either)
  w_lib="$(wpath "$native/$abi/lib")"; w_inc="$(wpath "$native/$abi/include")"; w_prefix="$(wpath "$native/$abi")"
  vpx_version="$(cat "$native/VPX_VERSION")"
  # extra cargo config for this ABI: cargo accepts no inline tables on the command line, but it accepts a file
  extra="$native/$abi/cargo-env.toml"
  cat > "$extra" <<TOML
[env]
VPX_LIB_DIR = { value = "$w_lib", force = true }
VPX_INCLUDE_DIR = { value = "$w_inc", force = true }
VPX_VERSION = { value = "$vpx_version", force = true }
VPX_STATIC = { value = "1", force = true }
TOML
  # --platform 26: getifaddrs needs API 24+, and libvpx was built for 26.
  # audiopus_sys adds "/lib" to LIBOPUS_LIB_DIR itself, so it gets the prefix folder. The VPX_* values are also given
  # in that file with force = true, because the Windows values in .cargo/config.toml [env] would win otherwise.
  LIBOPUS_STATIC=1 LIBOPUS_LIB_DIR="$w_prefix" \
  VPX_LIB_DIR="$w_lib" VPX_INCLUDE_DIR="$w_inc" VPX_VERSION="$vpx_version" VPX_STATIC=1 \
    cargo ndk --platform 26 -t "$abi" -o "$(wpath "$jni")" rustc $cargo_flag -p lancer --lib --crate-type cdylib \
      --config "$(wpath "$extra")"
  # cpal's oboe links the shared C++ runtime
  cp "$toolchain/sysroot/usr/lib/$triple/libc++_shared.so" "$jni/$abi/"
done

# version of the app (2026.N) and its code (N): a later build must have a higher code to install over an older one
version="$(tr -d '\r' < "$here/../../Cargo.toml" | sed -n 's/^version = "\([0-9]*\.[0-9]*\)\.0"$/\1/p' | head -n 1)"
[ -n "$version" ] || fail "app version (year.N.0) not found in the root Cargo.toml"

cd "$here/../../android"
gradle "$task" --project-cache-dir ../target/android/gradle-cache -PappVersion="$version" -PappCode="${version##*.}"
echo "APK: $(cd "$here/../.." && pwd)/target/android/build/outputs/apk/$profile/"
