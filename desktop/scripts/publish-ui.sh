#!/usr/bin/env bash
# Builds the interface (scripts/build-ui.sh: the phone app's screens) and packs app/dist-ui as a signed OTA bundle for the installed app version (see app/src/ui_ota.rs).
# Output: dist-ota/ui-<app>-<n>.zip(.sig) + latest.json. Copying to the server is a separate, approved step.
set -euo pipefail
cd "$(dirname "$0")/.."
# The same version the app compares against (CARGO_PKG_VERSION, from the workspace Cargo.toml).
APP=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
: "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD?set TAURI_SIGNING_PRIVATE_KEY_PASSWORD for the updater key}"
PREV=$(curl -fsS https://api.wiqoai.com/desktop-updates/ui/latest.json 2>/dev/null | python3 -c "import json,sys;d=json.load(sys.stdin);print(d['version'] if d['app']=='$APP' else 0)" 2>/dev/null || echo 0)
N=$((PREV + 1)); OUT=dist-ota; NAME="ui-$APP-$N.zip"
rm -rf "$OUT"; mkdir -p "$OUT"
bash scripts/build-ui.sh
(cd app/dist-ui && zip -qr "../../$OUT/$NAME" . -x '.*')
cargo tauri signer sign -f "$HOME/.tauri/wiqo-updater.key" "$OUT/$NAME" >/dev/null
SIG=$(cat "$OUT/$NAME.sig")
printf '{"app":"%s","version":%d,"url":"https://api.wiqoai.com/desktop-updates/ui/%s","signature":"%s"}\n' "$APP" "$N" "$NAME" "$SIG" > "$OUT/latest.json"
echo "Built $OUT/$NAME (app $APP, interface $N). To publish:"
echo "  scp $OUT/$NAME $OUT/latest.json root@84.247.172.213:/var/www/rova-backend/desktop-updates/ui/"
