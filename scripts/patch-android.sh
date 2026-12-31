#!/usr/bin/env bash
# Prepara el proyecto Android generado por `tauri android init`:
#  - permite HTTP en la LAN (los dispositivos se hablan por http://IP:47821)
#  - añade los permisos de red necesarios
#  - si hay keystore en el entorno, configura la firma de release
# Es idempotente: se puede ejecutar varias veces.
set -euo pipefail

GEN="src-tauri/gen/android"
MANIFEST="$GEN/app/src/main/AndroidManifest.xml"

if [ ! -f "$MANIFEST" ]; then
  echo "No existe $MANIFEST. Ejecuta antes: npx tauri android init" >&2
  exit 1
fi

python3 - "$MANIFEST" <<'EOF'
import re, sys
path = sys.argv[1]
xml = open(path, encoding="utf-8").read()

if "usesCleartextTraffic" not in xml:
    xml = re.sub(r"<application\b", '<application android:usesCleartextTraffic="true"', xml, count=1)

for perm in ["android.permission.INTERNET", "android.permission.ACCESS_NETWORK_STATE", "android.permission.ACCESS_WIFI_STATE"]:
    if perm not in xml:
        xml = re.sub(r"(<manifest\b[^>]*>)", r'\1\n    <uses-permission android:name="%s" />' % perm, xml, count=1)

open(path, "w", encoding="utf-8").write(xml)
print("AndroidManifest.xml parcheado")
EOF

if [ -n "${ANDROID_KEYSTORE_BASE64:-}" ]; then
  printf '%s' "$ANDROID_KEYSTORE_BASE64" | base64 --decode > "$PWD/$GEN/elink-release.jks"
  echo "Keystore de release preparado (la firma la hace scripts/sign-android.sh)"
else
  echo "Sin keystore en el entorno: el APK de release no se firmará"
fi
