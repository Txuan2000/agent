#!/usr/bin/env bash
# LAN test without a public relay: the relay runs on this computer and the phone reaches it as
# its own localhost through adb (so the page is a secure context and WebCrypto works).
#   ./android/lan-test.sh <phone-ip:debug-port>
# then in the agent: /rc http://127.0.0.1:8084   and open the printed link on the phone:
#   adb -s <phone> shell am start -a android.intent.action.VIEW -d "<link>" dev.dng.agentrc
set -euo pipefail
DEVICE="${1:?usage: lan-test.sh <phone-ip:debug-port>}"
adb connect "$DEVICE" >/dev/null
adb -s "$DEVICE" reverse tcp:8084 tcp:8084
echo "phone 127.0.0.1:8084 -> this computer's 127.0.0.1:8084 (start agent-relay here)"
