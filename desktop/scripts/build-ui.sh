#!/usr/bin/env bash
# The desktop window's interface: the phone app (mobile-wiqo/RovaAndroidRN) exported for the web, plus the small side windows
# (computer-use cursor, quick panel) that live here. Output: app/dist-ui, which tauri.conf.json serves (frontendDist).
# WIQO_RN points at the RN app (default ~/Desktop/mobile-wiqo/RovaAndroidRN).
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
RN="${WIQO_RN:-$HOME/Desktop/mobile-wiqo/RovaAndroidRN}"
OUT="$HERE/app/dist-ui"
# Without the phone app's source (CI) the committed build in app/dist-ui is used as it is.
if [ ! -x "$RN/scripts/export-desktop.sh" ] && [ -f "$OUT/index.html" ]; then echo "using the committed interface in $OUT"; exit 0; fi
rm -rf "$OUT"
"$RN/scripts/export-desktop.sh" "$OUT"
cp -R "$HERE"/app/side-windows/. "$OUT/"
# The boot logger runs before the bundle (desktop.log explains a blank window).
python3 - "$OUT/index.html" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
if "boot-log.js" not in s: s = s.replace("<head>", '<head><script src="/boot-log.js"></script>', 1)
open(p, "w").write(s)
PY
echo "desktop interface ready in $OUT"
