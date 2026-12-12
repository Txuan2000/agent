#!/usr/bin/env bash
# Builds android/build/agent-remote.apk with the Android SDK command-line tools only (no Gradle).
#   RELAY_HOST=rc.example.com LAN_HOSTS=192.168.0.104,192.168.0.101 ./android/build.sh
# RELAY_HOST: your relay's public host name (QR links to it open in the app).
# LAN_HOSTS: relays on the LAN reached over plain HTTP (QR links open in the app; cleartext allowed to them only).
set -euo pipefail
cd "$(dirname "$0")"
HOST="${RELAY_HOST:?set RELAY_HOST to your relay host, e.g. RELAY_HOST=rc.example.com}"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$LOCALAPPDATA/Android/Sdk}}"
BT="$SDK/build-tools/$(ls "$SDK/build-tools" | sort -V | tail -1)"
JAR="$SDK/platforms/$(ls "$SDK/platforms" | sort -V | tail -1)/android.jar"
EXE=""; BAT=""; [[ "${OS:-}" == "Windows_NT" ]] && { EXE=".exe"; BAT=".bat"; }
OUT=build; rm -rf "$OUT"; mkdir -p "$OUT/gen" "$OUT/classes" "$OUT/dex" "$OUT/res"
LAN_DATA=""; LAN_DOMAINS=""
IFS=',' read -ra LANS <<< "${LAN_HOSTS:-}"
for h in "${LANS[@]}"; do
  [[ -z "$h" ]] && continue
  LAN_DATA+="                <data android:scheme=\"http\" android:host=\"$h\" />\n"
  LAN_DOMAINS+="        <domain includeSubdomains=\"false\">$h</domain>\n"
done
PYTHON=$(command -v python3 >/dev/null && python3 -c "" 2>/dev/null && echo python3 || echo python)
"$PYTHON" - "$HOST" "$LAN_DATA" "$LAN_DOMAINS" "$OUT" <<'PY'
import sys, shutil, os
host, data, domains, out = sys.argv[1], sys.argv[2].replace("\\n", "\n"), sys.argv[3].replace("\\n", "\n"), sys.argv[4]
m = open("AndroidManifest.xml", encoding="utf-8").read().replace("@RELAY_HOST@", host).replace("@LAN_DATA@\n", data)
open(os.path.join(out, "AndroidManifest.xml"), "w", encoding="utf-8").write(m)
shutil.copytree("res", os.path.join(out, "res"), dirs_exist_ok=True)
p = os.path.join(out, "res", "xml", "network_security_config.xml")
nsc = open(p, encoding="utf-8").read().replace("@LAN_DOMAINS@\n", domains)  # read before opening for write
open(p, "w", encoding="utf-8").write(nsc)
PY

"$BT/aapt2$EXE" compile --dir "$OUT/res" -o "$OUT/res.zip"
"$BT/aapt2$EXE" link -I "$JAR" --manifest "$OUT/AndroidManifest.xml" --java "$OUT/gen" -A assets -o "$OUT/base.apk" "$OUT/res.zip"
javac -nowarn --release 11 -classpath "$JAR" -d "$OUT/classes" $(find src "$OUT/gen" -name '*.java')
"$BT/d8$BAT" --release --min-api 24 --lib "$JAR" --output "$OUT/dex" $(find "$OUT/classes" -name '*.class')
cp "$OUT/base.apk" "$OUT/unsigned.apk"
(cd "$OUT/dex" && jar uf ../unsigned.apk classes.dex)
"$BT/zipalign$EXE" -f -p 4 "$OUT/unsigned.apk" "$OUT/aligned.apk"

# debug signing key, created once (the standard Android debug keystore)
KS="${KEYSTORE:-$HOME/.android/debug.keystore}"
if [[ ! -f "$KS" ]]; then
  mkdir -p "$(dirname "$KS")"
  keytool -genkeypair -keystore "$KS" -storepass android -keypass android -alias androiddebugkey \
    -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null
fi
"$BT/apksigner$BAT" sign --ks "$KS" --ks-pass pass:android --key-pass pass:android --out "$OUT/agent-remote.apk" "$OUT/aligned.apk"
"$BT/apksigner$BAT" verify "$OUT/agent-remote.apk"
echo "built $(pwd)/$OUT/agent-remote.apk ($(du -h "$OUT/agent-remote.apk" | cut -f1)) for https://$HOST"
# For QR links to open the app directly (verified App Link), give the relay this fingerprint:
FP=$("$BT/apksigner$BAT" verify --print-certs "$OUT/agent-remote.apk" | sed -n 's/.*SHA-256 digest: //p' | head -1 | sed 's/../&:/g; s/:$//' | tr 'a-f' 'A-F')
echo "RELAY_ANDROID_SHA256=$FP"
