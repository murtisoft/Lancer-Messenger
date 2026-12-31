#!/usr/bin/env bash
#================================================================================================
# Builds the release APK, then installs and starts it on the phone over wireless ADB.
# Usage: bash resources/_scripts/android-run.sh [port]   (port: needed only when the phone cannot be found by itself)
#================================================================================================
PHONE_IP="${PHONE_IP:-192.168.0.20}"
#================================================================================================

set -euo pipefail


here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/android-env.sh"   # finds the SDK

fail() { echo "android-run.sh: $1" >&2; exit 1; }

adb="${ANDROID_HOME:-}/platform-tools/adb"
[ -x "$adb" ] || [ -x "$adb.exe" ] || adb="$(command -v adb)" || fail "adb not found"

connected() { "$adb" devices | tr -d '\r' | awk -v ip="$PHONE_IP:" 'index($1, ip) == 1 && $2 == "device" { print $1; exit }'; }

# connect before building, so a missing phone is reported at once
if [ -n "${1:-}" ]; then
  "$adb" connect "$PHONE_IP:$1"
  serial="$PHONE_IP:$1"
  "$adb" -s "$serial" get-state >/dev/null 2>&1 || fail "cannot connect to $serial"
else
  serial="$(connected)"
  if [ -z "$serial" ]; then
    # wireless debugging changes its port; the phone announces the current one on the network
    found="$("$adb" mdns services | tr -d '\r' | grep -F "$PHONE_IP:" | grep -v pairing | awk '{ print $NF; exit }')" || true
    "$adb" connect "${found:-$PHONE_IP:5555}"
    serial="$(connected)"
  fi
  [ -n "$serial" ] || fail "phone not found: run again with the port shown under Wireless debugging"
fi

ABIS="${ABIS:-arm64-v8a}" bash "$here/android-build.sh" release   # phones only; no emulator ABI

apk="$(ls -t "$here"/../../target/android/build/outputs/apk/release/*.apk | head -n 1)"
"$adb" -s "$serial" install -r "$apk"
"$adb" -s "$serial" shell am start -n app.lancer/.LancerActivity
