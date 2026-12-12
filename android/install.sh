#!/usr/bin/env bash
# Installs the app over Wi-Fi (Android 11+: Developer options > Wireless debugging).
#   ./android/install.sh 192.168.0.42:37000                 # already paired
#   ./android/install.sh 192.168.0.42:37000 192.168.0.42:41000 123456   # pair first (port + code from "Pair device with pairing code")
set -euo pipefail
cd "$(dirname "$0")"
DEVICE="${1:?usage: install.sh <phone-ip:debug-port> [<phone-ip:pair-port> <pairing-code>]}"
if [[ $# -ge 3 ]]; then adb pair "$2" "$3"; fi
adb connect "$DEVICE"
adb -s "$DEVICE" install -r build/agent-remote.apk
adb -s "$DEVICE" shell am start -n dev.dng.agentrc/.MainActivity >/dev/null
echo "installed and started on $DEVICE"
