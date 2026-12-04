#!/bin/bash
# Builds a Mac release of Wiqo: signed with Developer ID, notarized and stapled by Apple, plus the signed update archive and latest.json the
# updater reads from https://api.wiqoai.com/desktop-updates. This script submits to Apple's notary service and leaves the resulting packages on disk.
#
# One-time setup:
#   xcrun notarytool store-credentials wiqo-notary --apple-id <apple id> --team-id 7SRKKF75MC   (asks for an app-specific password)
#   The updater key is ~/.tauri/wiqo-updater.key (its public half is in app/tauri.conf.json); keep a copy somewhere safe: without it no
#   installed Wiqo accepts another update.
set -euo pipefail

cd "$(dirname "$0")/.."
KEY="${WIQO_UPDATER_KEY:-$HOME/.tauri/wiqo-updater.key}"
PROFILE="${WIQO_NOTARY_PROFILE:-wiqo-notary}"
VERSION=$(python3 -c 'import json; print(json.load(open("app/tauri.conf.json"))["version"])')
# One app for Apple Silicon and Intel Macs.
ARCH=universal
OUT="release/$VERSION"
APP="target/universal-apple-darwin/release/bundle/macos/Wiqo.app"
NOTES="${1:-}"

[ -f "$KEY" ] || { echo "updater key missing: $KEY"; exit 1; }
xcrun notarytool history --keychain-profile "$PROFILE" >/dev/null 2>&1 || { echo "notary profile '$PROFILE' missing (see the setup lines at the top)"; exit 1; }

echo "== helper that drives other apps (agent-desktop), signed so notarization accepts it"
scripts/build-helper.sh universal-apple-darwin app/binaries
codesign --force --options runtime --timestamp --sign "Developer ID Application: Osman Emre Koca (7SRKKF75MC)" app/binaries/agent-desktop

echo "== the local agent's loop (Pi, wiqo-pi); its runtime compiles code at run time, so it is signed with JIT entitlements"
pi-agent/build.sh universal
codesign --force --options runtime --timestamp --entitlements pi-agent/entitlements.plist --sign "Developer ID Application: Osman Emre Koca (7SRKKF75MC)" app/binaries/wiqo-pi

echo "== build $VERSION ($ARCH)"
# Sign the updater archive after the app has been stapled.
(cd app && cargo tauri build --target universal-apple-darwin --bundles app --config '{"bundle":{"createUpdaterArtifacts":false}}')

echo "== notarize the app"
mkdir -p "$OUT"
ditto -c -k --keepParent "$APP" "$OUT/notarize.zip"
xcrun notarytool submit "$OUT/notarize.zip" --keychain-profile "$PROFILE" --wait --output-format json | tee "$OUT/app-notarization.json"
jq -e '.status == "Accepted"' "$OUT/app-notarization.json" >/dev/null
xcrun stapler staple "$APP"
xcrun stapler validate "$APP"
codesign --verify --deep --strict "$APP"
spctl --assess --type execute "$APP"
rm "$OUT/notarize.zip"

echo "== update archive"
ARCHIVE="Wiqo_${VERSION}_${ARCH}.app.tar.gz"
tar -czf "$OUT/$ARCHIVE" -C "$(dirname "$APP")" Wiqo.app
env -u TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" cargo tauri signer sign -f "$KEY" -p "" "$OUT/$ARCHIVE" >/dev/null
SIGNATURE=$(cat "$OUT/$ARCHIVE.sig")

echo "== installer disk image"
DMG="Wiqo_${VERSION}_${ARCH}.dmg"
hdiutil create -volname Wiqo -srcfolder "$APP" -ov -format UDZO "$OUT/$DMG" >/dev/null
codesign --timestamp --sign "Developer ID Application: Osman Emre Koca (7SRKKF75MC)" "$OUT/$DMG"
xcrun notarytool submit "$OUT/$DMG" --keychain-profile "$PROFILE" --wait --output-format json | tee "$OUT/dmg-notarization.json"
jq -e '.status == "Accepted"' "$OUT/dmg-notarization.json" >/dev/null
xcrun stapler staple "$OUT/$DMG"
xcrun stapler validate "$OUT/$DMG"
codesign --verify --strict "$OUT/$DMG"
spctl --assess --type open --context context:primary-signature "$OUT/$DMG"

python3 - "$OUT" "$VERSION" "$ARCH" "$ARCHIVE" "$SIGNATURE" "$NOTES" <<'PY'
import json, sys, datetime, os
out, version, arch, archive, signature, notes = sys.argv[1:]
path = os.path.join(out, "latest.json")
release = {"version": version, "notes": notes, "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
           "platforms": {f"darwin-{target}": {"signature": signature, "url": f"https://api.wiqoai.com/desktop-updates/files/{archive}"}
                         for target in (["aarch64", "x86_64"] if arch == "universal" else [arch])}}
json.dump(release, open(path, "w"), indent=2)
PY

echo
echo "Ready in $OUT:"
ls -1 "$OUT"
echo
echo "To publish (after you say go): copy $ARCHIVE and latest.json to /var/www/rova-backend/desktop-updates/ on the server;"
echo "the backend must be deployed with routes/desktopUpdates.ts. The .dmg is the first-install download."
