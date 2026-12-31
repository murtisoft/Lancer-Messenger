#!/usr/bin/env bash
#================================================================================================
# Sourced by android-build.sh and android-build-native.sh: finds the Android SDK, NDK and JDK so nothing has to be on PATH.
# To override anything, create android/local.env (not committed) with lines such as:
#   ANDROID_HOME=/c/Users/me/AppData/Local/Android/Sdk
#   ANDROID_NDK_HOME=$ANDROID_HOME/ndk/27.0.12077973
#   JAVA_HOME="/c/Program Files/Android/Android Studio/jbr"
#================================================================================================
#   ANDROID_HOME=/c/Users/me/AppData/Local/Android/Sdk
#   ANDROID_NDK_HOME=$ANDROID_HOME/ndk/27.0.12077973
#   JAVA_HOME="/c/Program Files/Android/Android Studio/jbr"
#================================================================================================

_env_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
_env_native="$(cd "$_env_here/../.." && pwd)/target/android/native"
# shellcheck disable=SC1091
[ -f "$_env_here/../../android/local.env" ] && . "$_env_here/../../android/local.env"

_win() { [ -n "${1:-}" ] && command -v cygpath >/dev/null 2>&1 && cygpath -u "$1" 2>/dev/null; }

# cargo-installed tools (cargo-ndk) when MSYS lacks cargo's bin folder on PATH
for c in "$(_win "${USERPROFILE:-}")/.cargo/bin" "$HOME/.cargo/bin"; do
  # rustup's cargo goes first (it can add the Android targets; a pacman cargo cannot), other tools go last
  if [ -e "$c/rustup.exe" ] || [ -e "$c/rustup" ]; then PATH="$c:$PATH"; elif [ -d "$c" ]; then PATH="$PATH:$c"; fi
done

if [ -z "${ANDROID_HOME:-}" ]; then
  for c in "$(_win "${LOCALAPPDATA:-}")/Android/Sdk" "$HOME/Android/Sdk" "$HOME/Library/Android/sdk"; do
    [ -d "$c" ] && { ANDROID_HOME="$c"; break; }
  done
fi
# newest NDK installed by Android Studio
if [ -z "${ANDROID_NDK_HOME:-}" ] && [ -d "${ANDROID_HOME:-}/ndk" ]; then
  ANDROID_NDK_HOME="$(ls -d "$ANDROID_HOME"/ndk/* 2>/dev/null | sort -V | tail -n 1)" || true
fi
# Android Studio's bundled JDK, when no Java is set up
if [ -z "${JAVA_HOME:-}" ] && ! command -v java >/dev/null 2>&1; then
  for c in "$(_win "${PROGRAMFILES:-}")/Android/Android Studio/jbr" "/Applications/Android Studio.app/Contents/jbr/Contents/Home"; do
    [ -d "$c" ] && { JAVA_HOME="$c"; break; }
  done
fi
[ -n "${JAVA_HOME:-}" ] && { export JAVA_HOME; PATH="$JAVA_HOME/bin:$PATH"; }
# Windows programs (cargo build scripts, cargo-ndk, Gradle) cannot read /c/... paths, so pass C:/... (bash reads both)
if command -v cygpath >/dev/null 2>&1; then
  [ -n "${ANDROID_HOME:-}" ] && ANDROID_HOME="$(cygpath -m "$ANDROID_HOME")"
  [ -n "${ANDROID_NDK_HOME:-}" ] && ANDROID_NDK_HOME="$(cygpath -m "$ANDROID_NDK_HOME")"
fi
# Slint's Android backend picks the newest platform folder, and 36.1 / 37.0 confuse it: name API 34's jar directly
if [ -z "${ANDROID_JAR:-}" ] && [ -n "${ANDROID_HOME:-}" ] && [ -f "$ANDROID_HOME/platforms/android-34/android.jar" ]; then
  ANDROID_JAR="$ANDROID_HOME/platforms/android-34/android.jar"
fi
[ -n "${ANDROID_JAR:-}" ] && export ANDROID_JAR
[ -n "${ANDROID_HOME:-}" ] && export ANDROID_HOME
[ -n "${ANDROID_NDK_HOME:-}" ] && export ANDROID_NDK_HOME

# Gradle finds the SDK through local.properties (Windows form of the path)
if [ -n "${ANDROID_HOME:-}" ] && [ ! -f "$_env_here/../../android/local.properties" ]; then
  _sdk="$ANDROID_HOME"
  command -v cygpath >/dev/null 2>&1 && _sdk="$(cygpath -m "$ANDROID_HOME")"
  echo "sdk.dir=$_sdk" > "$_env_here/../../android/local.properties"
fi

# Gradle: the Android Gradle plugin used here (8.5.2) needs Gradle 8.7 to 8.x, so a newer one from pacman will not do.
# Use gradle from PATH, else one Android Studio already downloaded, else download 8.9 once into target/android/native/gradle.
if ! command -v gradle >/dev/null 2>&1; then
  _dists="$(_win "${USERPROFILE:-}")/.gradle/wrapper/dists"
  _g="$(ls -d "$_dists"/gradle-8.*-bin/*/gradle-8.* 2>/dev/null | sort -V | tail -n 1)" || true
  if [ -z "$_g" ]; then
    _g="$_env_native/gradle/gradle-8.9"
    # .verified marks a download that passed the checksum and was fully extracted
    if [ ! -f "$_g/.verified" ] && command -v curl >/dev/null 2>&1; then
      echo "android-env.sh: downloading Gradle 8.9 (once)"
      _tmp="$_env_native/gradle/tmp"
      rm -rf "$_tmp" "$_g"
      mkdir -p "$_tmp"
      curl -fsSL -o "$_tmp/gradle.zip" https://services.gradle.org/distributions/gradle-8.9-bin.zip &&
        echo "d725d707bfabd4dfdc958c624003b3c80accc03f7037b5122c4b1d0ef15cecab *$_tmp/gradle.zip" | sha256sum -c --quiet - &&
        (cd "$_tmp" && { unzip -q gradle.zip 2>/dev/null || tar -xf gradle.zip; }) &&
        touch "$_tmp/gradle-8.9/.verified" &&
        mv "$_tmp/gradle-8.9" "$_g"
      rm -rf "$_tmp"
    fi
  fi
  [ -d "$_g/bin" ] && PATH="$_g/bin:$PATH"
fi

# the callers use `set -e -o pipefail`: never end on a failed test
true
