#!/usr/bin/env bash
# Alinea y firma un APK de release con el keystore de ELink.
# Uso: bash scripts/sign-android.sh <apk-sin-firmar> <apk-salida>
# Requiere: ANDROID_HOME, src-tauri/gen/android/elink-release.jks (lo deja patch-android.sh),
#           ANDROID_KEY_ALIAS, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_PASSWORD
set -euo pipefail

IN="$1"
OUT="$2"
KS="$PWD/src-tauri/gen/android/elink-release.jks"
BT="$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)"
ALIGNED="$(mktemp -d)/aligned.apk"

"$BT/zipalign" -f -p 4 "$IN" "$ALIGNED"
"$BT/apksigner" sign \
  --ks "$KS" \
  --ks-key-alias "$ANDROID_KEY_ALIAS" \
  --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
  --key-pass env:ANDROID_KEY_PASSWORD \
  --out "$OUT" "$ALIGNED"
"$BT/apksigner" verify --print-certs "$OUT" | head -3
echo "APK firmado: $OUT"
