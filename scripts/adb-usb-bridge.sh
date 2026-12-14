#!/usr/bin/env bash
set -euo pipefail

PORT="${1:-47821}"

if ! [[ "$PORT" =~ ^[0-9]+$ ]] || [ "$PORT" -lt 1 ] || [ "$PORT" -gt 65535 ]; then
  echo "Error: invalid TCP port '$PORT' (expected 1..65535)" >&2
  exit 2
fi

if ! command -v adb >/dev/null 2>&1; then
  echo "Error: 'adb' (Android Debug Bridge) is not installed or not in PATH." >&2
  echo "On Linux Mint / Ubuntu, install it with:" >&2
  echo "  sudo apt update && sudo apt install -y android-tools-adb" >&2
  exit 1
fi

adb start-server >/dev/null

DEVICES_OUTPUT="$(adb devices)"
AUTHORIZED_SERIALS=()
UNAUTHORIZED_SERIALS=()
OFFLINE_SERIALS=()

while IFS= read -r line; do
  [ -z "$line" ] && continue
  case "$line" in
    List\ of\ devices*) continue ;;
    *\	device)
      AUTHORIZED_SERIALS+=("${line%%$'\t'*}")
      ;;
    *\	unauthorized)
      UNAUTHORIZED_SERIALS+=("${line%%$'\t'*}")
      ;;
    *\	offline)
      OFFLINE_SERIALS+=("${line%%$'\t'*}")
      ;;
  esac
done <<< "$DEVICES_OUTPUT"

if [ "${#AUTHORIZED_SERIALS[@]}" -eq 0 ]; then
  if [ "${#UNAUTHORIZED_SERIALS[@]}" -gt 0 ]; then
    echo "Android device detected (${UNAUTHORIZED_SERIALS[*]}), but USB debugging is UNAUTHORIZED." >&2
    echo "Unlock your phone and tap 'Allow USB debugging' on the RSA prompt, then re-run this script." >&2
    exit 3
  fi
  if [ "${#OFFLINE_SERIALS[@]}" -gt 0 ]; then
    echo "Android device detected (${OFFLINE_SERIALS[*]}), but status is OFFLINE. Unplug and reconnect the USB cable." >&2
    exit 4
  fi
  echo "No Android USB device found." >&2
  echo "1. Connect your phone via USB cable (data-capable, not charge-only)." >&2
  echo "2. Enable Settings -> Developer Options -> USB Debugging." >&2
  echo "3. Re-run: $0 $PORT" >&2
  exit 5
fi

TARGET_SERIAL="${ADB_SERIAL:-}"
if [ -n "$TARGET_SERIAL" ]; then
  adb -s "$TARGET_SERIAL" reverse "tcp:${PORT}" "tcp:${PORT}"
  echo "Configured USB ADB reverse on device ${TARGET_SERIAL}:"
  adb -s "$TARGET_SERIAL" reverse --list
else
  for serial in "${AUTHORIZED_SERIALS[@]}"; do
    adb -s "$serial" reverse "tcp:${PORT}" "tcp:${PORT}"
    echo "Configured USB ADB reverse on device ${serial}:"
    adb -s "$serial" reverse --list
  done
fi

echo ""
echo "KlipDeck USB bridge active! Open on your Android phone (secure context enabled for PWA install & WakeLock):"
echo "  http://127.0.0.1:${PORT}"
