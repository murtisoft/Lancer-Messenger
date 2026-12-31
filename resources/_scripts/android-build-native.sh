#!/usr/bin/env bash
#================================================================================================
# Builds the C libraries Lancer needs for Android with the NDK: libopus (audiopus) and libvpx (libvpx-native-sys).
# Result: target/android/native/<abi>/{lib,include}, static libraries (PIC), used by `android-build.sh` through
# LIBOPUS_LIB_DIR / VPX_LIB_DIR. Run once (and again after changing the versions below).
# Needs: ANDROID_NDK_HOME, cmake, make, curl, tar. Sources are downloaded to target/android/native/src.
# Usage: resources/_scripts/android-build-native.sh
#================================================================================================

set -euo pipefail

OPUS_VERSION="${OPUS_VERSION:-1.5.2}"
VPX_VERSION="${VPX_VERSION:-1.14.1}"
# SHA-256 of the source archives; set these too when overriding a version
OPUS_SHA256="${OPUS_SHA256:-65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1}"
VPX_SHA256="${VPX_SHA256:-901747254d80a7937c933d03bd7c5d41e8e6c883e0665fadcb172542167c7977}"
API=26
ABIS="arm64-v8a x86_64"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/android-env.sh"   # finds the SDK / NDK / JDK (override in android/local.env)
native="$(cd "$here/../.." && pwd)/target/android/native"
src="$native/src"

fail() { echo "android-build-native.sh: $1" >&2; exit 1; }

[ -n "${ANDROID_NDK_HOME:-}" ] && [ -d "$ANDROID_NDK_HOME" ] || fail "ANDROID_NDK_HOME is not set or does not exist"
for tool in cmake make curl tar sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool not found"
done
toolchain="$(ls -d "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/* | head -n 1)"
[ -d "$toolchain/bin" ] || fail "no LLVM toolchain in the NDK"

mkdir -p "$src"
fetch() { # url, directory name inside the archive, sha256
  # the marker is only present in a folder that was verified and fully extracted
  [ "$(cat "$src/$2/.sha256" 2>/dev/null)" = "$3" ] && return 0
  local tmp="$src/tmp-$2"
  rm -rf "$tmp" "$src/$2"
  mkdir -p "$tmp"
  echo "downloading $1"
  curl -fsSL -o "$tmp/archive.tar.gz" "$1"
  echo "$3 *$tmp/archive.tar.gz" | sha256sum -c --quiet - || fail "checksum mismatch: $1"
  tar -xzf "$tmp/archive.tar.gz" -C "$tmp"
  [ -d "$tmp/$2" ] || fail "archive did not contain $2"
  echo "$3" > "$tmp/$2/.sha256"
  mv "$tmp/$2" "$src/$2"
  rm -rf "$tmp"
}
fetch "https://downloads.xiph.org/releases/opus/opus-$OPUS_VERSION.tar.gz" "opus-$OPUS_VERSION" "$OPUS_SHA256"
fetch "https://github.com/webmproject/libvpx/archive/refs/tags/v$VPX_VERSION.tar.gz" "libvpx-$VPX_VERSION" "$VPX_SHA256"

for abi in $ABIS; do
  out="$native/$abi"
  case "$abi" in
    arm64-v8a) triple="aarch64-linux-android"; vpx_target="arm64-android-gcc" ;;
    x86_64)    triple="x86_64-linux-android";  vpx_target="x86_64-android-gcc" ;;
  esac

  stamp="$out/lib/.opus-version"   # written only after a successful build
  if [ ! -f "$out/lib/libopus.a" ] || [ "$(cat "$stamp" 2>/dev/null)" != "$OPUS_VERSION" ]; then
    rm -f "$stamp"
    echo "== libopus $OPUS_VERSION for $abi"
    build="$native/build/opus-$abi"
    rm -rf "$build"
    cmake -S "$src/opus-$OPUS_VERSION" -B "$build" \
      -DCMAKE_TOOLCHAIN_FILE="$ANDROID_NDK_HOME/build/cmake/android.toolchain.cmake" \
      -DANDROID_ABI="$abi" -DANDROID_PLATFORM="android-$API" \
      -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
      -DOPUS_BUILD_PROGRAMS=OFF -DOPUS_BUILD_TESTING=OFF -DCMAKE_INSTALL_PREFIX="$out"
    cmake --build "$build" --target install -j
    echo "$OPUS_VERSION" > "$stamp"
  fi

  stamp="$out/lib/.vpx-version"   # written only after a successful build
  if [ ! -f "$out/lib/libvpx.a" ] || [ "$(cat "$stamp" 2>/dev/null)" != "$VPX_VERSION" ]; then
    rm -f "$stamp"
    echo "== libvpx $VPX_VERSION for $abi"
    build="$native/build/vpx-$abi"
    rm -rf "$build"
    mkdir -p "$build"
    (
      cd "$build"
      if [ -f "$toolchain/bin/clang.exe" ]; then
        # Windows NDK: the <triple><api>-clang wrappers are .cmd files that bash cannot run, so call clang itself
        cc="$toolchain/bin/clang.exe --target=${triple}${API}"; cxx="$toolchain/bin/clang++.exe --target=${triple}${API}"
      else
        cc="$toolchain/bin/${triple}${API}-clang"; cxx="$toolchain/bin/${triple}${API}-clang++"
      fi
      # no --sdk-path: libvpx 1.14 has dropped it, the compiler comes from CC (NDK r23+ standalone toolchain)
      export CC="$cc" CXX="$cxx" LD="$cc"
      export AR="$toolchain/bin/llvm-ar" STRIP="$toolchain/bin/llvm-strip"
      "$src/libvpx-$VPX_VERSION/configure" --target="$vpx_target" \
        --prefix="$out" --enable-pic --enable-static --disable-shared \
        --disable-examples --disable-tools --disable-docs --disable-unit-tests
      make -j"$(nproc 2>/dev/null || echo 4)"
      make install
    )
    echo "$VPX_VERSION" > "$stamp"
  fi
done

echo "$VPX_VERSION" > "$native/VPX_VERSION"
echo "done: $native/<abi>/lib and include"
