#!/usr/bin/env bash
# Builds the Pi agent loop into one program per platform, next to the other bundled helpers: app/binaries/wiqo-pi[.exe].
# Usage: pi-agent/build.sh [darwin-arm64|darwin-x64|universal|windows-x64]   (default: this computer)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="$HERE/../app/binaries"
BUN="${BUN:-$(command -v bun || echo "$HOME/.bun/bin/bun")}"
cd "$HERE"
[ -d node_modules ] || npm ci --no-audit --no-fund
mkdir -p "$OUT"
compile() { "$BUN" build --compile --minify --target="bun-$1" main.ts --outfile "$2"; }
case "${1:-}" in
  universal)
    compile darwin-arm64 "$OUT/wiqo-pi-arm64"
    compile darwin-x64 "$OUT/wiqo-pi-x64"
    lipo -create -output "$OUT/wiqo-pi" "$OUT/wiqo-pi-arm64" "$OUT/wiqo-pi-x64"
    rm "$OUT/wiqo-pi-arm64" "$OUT/wiqo-pi-x64" ;;
  windows-x64) compile windows-x64 "$OUT/wiqo-pi.exe" ;;
  "") "$BUN" build --compile --minify main.ts --outfile "$OUT/wiqo-pi" ;;
  *) compile "$1" "$OUT/wiqo-pi" ;;
esac
echo "built $(ls "$OUT" | grep wiqo-pi | tr '\n' ' ')"
